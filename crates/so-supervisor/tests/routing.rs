#![allow(clippy::unwrap_used)]
//! Auto routing and failover (SPEC 8.3, 8.5) against the scripted fake harness.

mod common;

use common::*;
use serde_json::{Value, json};
use so_core::proto::{METHOD_CANCEL_AGENT, RouteResult, RouteSource, RunRef, RunView};
use so_core::{ErrorKind, Harness, Isolation, RunState};

/// The model ref of a claude model at medium effort.
fn claude(model: &str) -> String {
    format!("claude/{model}/medium")
}

/// Claude accounts only: no decider key, one choice.
fn routed_env() -> Env {
    let mut env = Env::new();
    env.config.router.levels = levels(&[&claude("claude-sonnet-5-5")]);
    env.config.router.jev.key_env = "SO_ROUTING_TEST_NO_SUCH_KEY".into();
    env
}

fn quota_script() -> String {
    script(&[
        json!({"expect_stdin_contains": PROMPT}),
        json!({"stdout": init_msg()}),
        json!({"stdout": result_msg(json!({"is_error": true, "result": "Claude AI usage limit reached"}))}),
    ])
}

/// A harness that takes the prompt and then keeps the run alive until it is cancelled.
fn idle_script() -> String {
    script(&[json!({"expect_stdin_contains": PROMPT})])
}

fn auto_params(env: &Env) -> so_core::proto::SpawnParams {
    let mut p = env.spawn_params("unused");
    p.harness = None;
    p.account = None;
    p.isolation = Some(Isolation::None);
    p.wait = true;
    p
}

fn events<'a>(v: &'a RunView, name: &str) -> Vec<&'a so_core::Event> {
    v.recent_events
        .iter()
        .filter(|e| e.event_type.as_str() == name)
        .collect()
}

/// Polls until `name` has read a stdin line containing `needle`. The harness log is shared
/// by every run on that account, so waiting for a fixed number of lines can return on some
/// other run's prompt before the note this test cares about has been delivered.
async fn wait_stdin_containing(env: &Env, name: &str, needle: &str) -> Vec<String> {
    for _ in 0..400 {
        let said = env.stdin_lines(name);
        if said.iter().any(|l| l.contains(needle)) {
            return said;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!(
        "{name} never read a stdin line containing {needle:?}: {:?}",
        env.stdin_lines(name)
    );
}

#[tokio::test]
async fn auto_routing_picks_an_account_and_records_the_decision() {
    let env = routed_env();
    env.account("claude-a", 2, &ok_script(&[]));
    env.account("claude-b", 2, &ok_script(&[]));
    let h = env.start().await;
    let c = env.client(&h).await;

    let r = spawn(&c, auto_params(&env)).await;
    assert_eq!(r.state, RunState::Succeeded, "{r:?}");
    let v = view(&c, &r.run_id).await;
    assert_eq!(v.harness, Some(Harness::Claude));
    assert_eq!(v.account.as_deref(), Some("claude-a"));
    assert_eq!(v.model.as_deref(), Some("claude-sonnet-5-5"));

    // The decision is stored in the shape the web API parses (a `RouteResult`).
    let ev = events(&v, "route_decision");
    assert_eq!(ev.len(), 1, "{:?}", types(&v));
    let result: RouteResult = serde_json::from_value(ev[0].data.clone()).unwrap();
    assert_eq!(result.choice_id, "claude/claude-sonnet-5-5/medium");
    assert_eq!(result.account, "claude-a");
    assert_eq!(result.source, RouteSource::Heuristic);
    assert_eq!(result.ranked_accounts, vec!["claude-a", "claude-b"]);
    assert!(
        !ev[0].data.to_string().contains(PROMPT),
        "no task text in the decision"
    );
    // The launch used the choice's model and effort.
    let argv = &env.launches("claude-a")[0];
    let at = |flag: &str| {
        argv.iter()
            .position(|a| a == flag)
            .map(|i| argv[i + 1].clone())
    };
    assert_eq!(at("--model").as_deref(), Some("claude-sonnet-5-5"));
    assert_eq!(at("--effort").as_deref(), Some("medium"));
    h.shutdown().await;
}

#[tokio::test]
async fn a_reserved_account_is_routed_only_when_pinned() {
    let mut env = routed_env();
    env.config
        .orchestrator
        .reserved_accounts
        .push("claude-a".into());
    env.account("claude-a", 2, &ok_script(&[]));
    let h = env.start().await;
    let c = env.client(&h).await;

    // Auto routing never takes the reserved account, and it is the only one.
    let err = c
        .call::<_, Value>(so_core::proto::METHOD_SPAWN_AGENT, auto_params(&env))
        .await
        .unwrap_err();
    assert_eq!(rpc_code(err), so_core::proto::UNAVAILABLE);
    assert!(env.launches("claude-a").is_empty());

    // Naming it is the explicit way in.
    let mut p = auto_params(&env);
    p.account = Some("claude-a".into());
    let r = spawn(&c, p).await;
    assert_eq!(r.state, RunState::Succeeded, "{r:?}");
    assert_eq!(
        view(&c, &r.run_id).await.account.as_deref(),
        Some("claude-a")
    );
    h.shutdown().await;
}

#[tokio::test]
async fn pinned_fields_are_respected() {
    let env = routed_env();
    env.account("claude-a", 2, &ok_script(&[]));
    env.account("claude-b", 2, &ok_script(&[]));
    let h = env.start().await;
    let c = env.client(&h).await;

    // An account named without a harness: the router keeps to it.
    let mut p = auto_params(&env);
    p.account = Some("claude-b".into());
    let r = spawn(&c, p).await;
    assert_eq!(r.state, RunState::Succeeded, "{r:?}");
    assert_eq!(
        view(&c, &r.run_id).await.account.as_deref(),
        Some("claude-b")
    );

    // A harness, model and effort named: they reach the harness unchanged, even though no
    // choice has that model.
    let mut p = auto_params(&env);
    p.harness = Some("claude".into());
    p.model = Some("claude-opus-9".into());
    p.effort = Some("high".into());
    let r = spawn(&c, p).await;
    assert_eq!(r.state, RunState::Succeeded, "{r:?}");
    let v = view(&c, &r.run_id).await;
    assert_eq!(v.model.as_deref(), Some("claude-opus-9"));
    let route: RouteResult =
        serde_json::from_value(events(&v, "route_decision")[0].data.clone()).unwrap();
    assert_eq!(route.source, RouteSource::Pinned);
    let argv = env.launches(v.account.as_deref().unwrap()).pop().unwrap();
    assert!(argv.windows(2).any(|w| w == ["--model", "claude-opus-9"]));
    assert!(argv.windows(2).any(|w| w == ["--effort", "high"]));

    // `harness: auto` is the same as leaving it out.
    let mut p = auto_params(&env);
    p.harness = Some("auto".into());
    assert_eq!(spawn(&c, p).await.state, RunState::Succeeded);

    // Harness and account both named: nothing is routed, nothing is recorded.
    let mut p = env.spawn_params("claude-b");
    p.isolation = Some(Isolation::None);
    p.wait = true;
    let r = spawn(&c, p).await;
    let v = view(&c, &r.run_id).await;
    assert_eq!(v.account.as_deref(), Some("claude-b"));
    assert!(events(&v, "route_decision").is_empty());
    h.shutdown().await;
}

#[tokio::test]
async fn a_harness_pin_works_without_a_matching_choice() {
    let mut env = routed_env();
    env.config.router.levels = Vec::new();
    env.account("claude-a", 2, &ok_script(&[]));
    let h = env.start().await;
    let c = env.client(&h).await;
    let mut p = auto_params(&env);
    p.harness = Some("claude".into());
    let r = spawn(&c, p).await;
    assert_eq!(r.state, RunState::Succeeded, "{r:?}");
    let v = view(&c, &r.run_id).await;
    assert_eq!(v.account.as_deref(), Some("claude-a"));
    // With no harness named and no choice, routing says why nothing can run.
    let err = c
        .call::<_, Value>(so_core::proto::METHOD_SPAWN_AGENT, auto_params(&env))
        .await
        .unwrap_err();
    assert_eq!(rpc_code(err), so_core::proto::UNAVAILABLE);
    h.shutdown().await;
}

#[tokio::test]
async fn quota_error_fails_over_to_the_next_account() {
    let env = routed_env();
    env.account("claude-a", 2, &quota_script());
    env.account("claude-b", 2, &ok_script(&[]));
    let h = env.start().await;
    let c = env.client(&h).await;

    let r = spawn(&c, auto_params(&env)).await;
    assert_eq!(r.state, RunState::Succeeded, "{r:?}");
    let v = view(&c, &r.run_id).await;
    assert_eq!(v.account.as_deref(), Some("claude-b"));
    assert_eq!(v.result, Some(json!("done")));

    let f = events(&v, "failover");
    assert_eq!(f.len(), 1, "{:?}", types(&v));
    assert_eq!(f[0].data["from"], "claude-a");
    assert_eq!(f[0].data["to"], "claude-b");
    assert_eq!(f[0].data["error_kind"], "quota");
    // The new attempt follows the failover, and the second decision is recorded.
    let t = types(&v);
    let pos = |n: &str| t.iter().position(|x| *x == n).unwrap();
    assert!(pos("failover") < t.iter().rposition(|x| *x == "attempt_started").unwrap());
    assert_eq!(events(&v, "route_decision").len(), 2);

    // Two attempts on two accounts, and the first account is out of rotation.
    let store = env.store();
    let attempts = store.list_attempts(&r.run_id, 10).unwrap();
    let on: Vec<(&str, Option<&str>)> = attempts
        .iter()
        .map(|a| (a.account.as_str(), a.outcome.as_deref()))
        .collect();
    assert_eq!(
        on,
        vec![
            ("claude-a", Some("failover")),
            ("claude-b", Some("succeeded"))
        ]
    );
    assert!(store.get_flag("claude-a", "default").unwrap().is_some());
    assert!(store.get_flag("claude-b", "default").unwrap().is_none());
    // No slot is left behind on either account.
    assert_eq!(store.count_active_runs_by_account("claude-a").unwrap(), 0);
    assert_eq!(store.count_active_runs_by_account("claude-b").unwrap(), 0);
    // The run kept its id; the second account was launched once, the first once.
    assert_eq!(env.launches("claude-a").len(), 1);
    assert_eq!(env.launches("claude-b").len(), 1);
    // The new account was told what happened, after the original task.
    let said = env.wait_stdin_lines("claude-b", 1).await;
    // The first stdin line is the failover prompt (task plus the quota note).
    assert!(
        said[0].contains(PROMPT) && said[0].contains("ran out of quota"),
        "{said:?}"
    );
    h.shutdown().await;
}

#[tokio::test]
async fn failover_stops_when_no_account_is_left() {
    let env = routed_env();
    env.account("claude-a", 2, &quota_script());
    env.account("claude-b", 2, &quota_script());
    let h = env.start().await;
    let c = env.client(&h).await;

    let r = spawn(&c, auto_params(&env)).await;
    assert_eq!(r.state, RunState::Failed, "{r:?}");
    assert_eq!(r.error_kind, Some(ErrorKind::Quota));
    let v = view(&c, &r.run_id).await;
    let reason = events(&v, "run_finished")[0].data["reason"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        reason.contains("no account") && reason.contains("claude-a, claude-b"),
        "{reason}"
    );
    assert_eq!(events(&v, "failover").len(), 1);
    let store = env.store();
    assert_eq!(store.list_attempts(&r.run_id, 10).unwrap().len(), 2);
    assert_eq!(store.count_active_runs_by_account("claude-b").unwrap(), 0);
    h.shutdown().await;
}

#[tokio::test]
async fn failover_with_every_target_full_waits_in_the_queue_and_starts_on_the_freed_account() {
    let env = routed_env();
    env.account("claude-a", 2, &quota_script());
    env.account("claude-b", 1, &idle_script());
    let h = env.start().await;
    let c = env.client(&h).await;

    // `claude-b` is full with a run of someone else.
    let mut occupant = env.spawn_params("claude-b");
    occupant.isolation = Some(Isolation::None);
    let occupant = spawn(&c, occupant).await;
    wait_state(&c, &occupant.run_id, RunState::Running).await;

    let mut p = auto_params(&env);
    p.wait = false;
    let r = spawn(&c, p).await;
    // It hits the limit on `claude-a` and, with nowhere to go, waits with its failover pending.
    wait_state(&c, &r.run_id, RunState::Queued).await;
    let v = view(&c, &r.run_id).await;
    assert_eq!(v.account.as_deref(), Some("claude-b"));
    assert!(
        events(&v, "failover").is_empty(),
        "announced only once it starts"
    );
    assert!(
        env.store()
            .get_failover_pending(&r.run_id)
            .unwrap()
            .is_some()
    );
    assert_eq!(
        env.store()
            .count_active_runs_by_account("claude-a")
            .unwrap(),
        0
    );

    // The occupant ends; the queued run starts on the freed account, fresh, with the note.
    // (An account's native session is not portable to another account.)
    let _: RunView = c
        .call(
            METHOD_CANCEL_AGENT,
            RunRef {
                run: occupant.run_id,
            },
        )
        .await
        .unwrap();
    wait_state(&c, &r.run_id, RunState::Running).await;
    let v = view(&c, &r.run_id).await;
    let f = events(&v, "failover");
    assert_eq!(f.len(), 1, "{:?}", types(&v));
    assert_eq!(
        (f[0].data["from"].as_str(), f[0].data["to"].as_str()),
        (Some("claude-a"), Some("claude-b"))
    );
    assert!(
        env.store()
            .get_failover_pending(&r.run_id)
            .unwrap()
            .is_none()
    );
    // `claude-b` also served the occupant, so wait for the note itself, not for the first
    // line in the shared log.
    let said = wait_stdin_containing(&env, "claude-b", "ran out of quota").await;
    assert!(said.iter().any(|l| l.contains("ran out of quota")));
    let attempts = env.store().list_attempts(&r.run_id, 10).unwrap();
    assert_eq!(attempts[0].outcome.as_deref(), Some("failover"));
    assert_eq!(attempts.len(), 2);
    let _: RunView = c
        .call(METHOD_CANCEL_AGENT, RunRef { run: r.run_id })
        .await
        .unwrap();
    h.shutdown().await;
}

#[tokio::test]
async fn an_over_cap_auto_spawn_moves_to_the_account_that_frees_up() {
    let env = routed_env();
    env.account("claude-a", 1, &idle_script());
    env.account("claude-b", 1, &idle_script());
    let h = env.start().await;
    let c = env.client(&h).await;
    let hold = |acct: &str| {
        let mut p = env.spawn_params(acct);
        p.isolation = Some(Isolation::None);
        p
    };
    let r1 = spawn(&c, hold("claude-a")).await;
    let r2 = spawn(&c, hold("claude-b")).await;
    wait_state(&c, &r1.run_id, RunState::Running).await;
    wait_state(&c, &r2.run_id, RunState::Running).await;

    // Both accounts are full: the spawn queues on whichever ranks best.
    let mut p = auto_params(&env);
    p.wait = false;
    let q = spawn(&c, p).await;
    assert_eq!(q.state, RunState::Queued);
    let first = view(&c, &q.run_id).await.account.unwrap();
    let (stay, free) = if first == "claude-a" {
        (r1.run_id.clone(), r2.run_id.clone())
    } else {
        (r2.run_id.clone(), r1.run_id.clone())
    };
    let other = if first == "claude-a" {
        "claude-b"
    } else {
        "claude-a"
    };

    // The other account frees up first: the queued run takes it instead of waiting.
    let _: RunView = c
        .call(METHOD_CANCEL_AGENT, RunRef { run: free })
        .await
        .unwrap();
    wait_state(&c, &q.run_id, RunState::Running).await;
    let v = view(&c, &q.run_id).await;
    assert_eq!(v.account.as_deref(), Some(other));
    assert_eq!(
        events(&v, "route_decision").len(),
        2,
        "the move is recorded at launch"
    );
    assert_eq!(env.store().count_active_runs_by_account(&first).unwrap(), 1);
    for r in [q.run_id, stay] {
        let _: RunView = c
            .call(METHOD_CANCEL_AGENT, RunRef { run: r })
            .await
            .unwrap();
    }
    h.shutdown().await;
}

#[tokio::test]
async fn a_resumed_run_fails_over_with_the_resume_prompt() {
    let env = routed_env();
    env.account("claude-a", 2, &ok_script(&[]));
    env.account(
        "claude-b",
        2,
        &script(&[
            // Only the resume message gets this account going.
            json!({"expect_stdin_contains": "again please"}),
            json!({"stdout": init_msg()}),
            json!({"stdout": result_msg(json!({"result": "second"}))}),
        ]),
    );
    let h = env.start().await;
    let c = env.client(&h).await;
    let r = spawn(&c, auto_params(&env)).await;
    assert_eq!(r.state, RunState::Succeeded, "{r:?}");

    // The next turn on `claude-a` hits its limit.
    env.account("claude-a", 2, &quota_script_for("again please"));
    let _: Value = c
        .call(
            so_core::proto::METHOD_SEND_MESSAGE,
            json!({"run": r.run_id, "text": "again please"}),
        )
        .await
        .unwrap();
    for _ in 0..400 {
        let v = view(&c, &r.run_id).await;
        if v.state == RunState::Succeeded && v.account.as_deref() == Some("claude-b") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let v = view(&c, &r.run_id).await;
    assert_eq!(v.account.as_deref(), Some("claude-b"), "{:?}", types(&v));
    assert_eq!(v.result, Some(json!("second")));
    let said = env.wait_stdin_lines("claude-b", 1).await;
    // The first stdin line is the failover prompt (task plus the quota note).
    assert!(
        said[0].contains("again please") && !said[0].contains(PROMPT),
        "{said:?}"
    );
    h.shutdown().await;
}

fn quota_script_for(prompt: &str) -> String {
    script(&[
        json!({"expect_stdin_contains": prompt}),
        json!({"stdout": init_msg()}),
        json!({"stdout": result_msg(json!({"is_error": true, "result": "Claude AI usage limit reached"}))}),
    ])
}

#[tokio::test]
async fn cancelling_while_a_run_fails_over_leaves_nothing_running() {
    let env = routed_env();
    env.account("claude-a", 2, &quota_script());
    env.account("claude-b", 2, &idle_script());
    let h = env.start().await;
    let c = env.client(&h).await;
    h.state()
        .runs
        .set_launch_delay(std::time::Duration::from_millis(600));

    let mut p = auto_params(&env);
    p.wait = false;
    let r = spawn(&c, p).await;
    // As soon as the slot has moved to `claude-b` (its launch is still delayed), cancel.
    for _ in 0..800 {
        if view(&c, &r.run_id).await.account.as_deref() == Some("claude-b") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let _: RunView = c
        .call(
            METHOD_CANCEL_AGENT,
            RunRef {
                run: r.run_id.clone(),
            },
        )
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    let v = view(&c, &r.run_id).await;
    assert_eq!(v.state, RunState::Cancelled, "{:?}", types(&v));
    assert_eq!(h.state().runs.live_count(), 0);
    assert_eq!(
        env.store()
            .count_active_runs_by_account("claude-b")
            .unwrap(),
        0
    );
    h.shutdown().await;
}

#[tokio::test]
async fn a_named_account_does_not_fail_over() {
    let env = routed_env();
    env.account("claude-a", 2, &quota_script());
    env.account("claude-b", 2, &ok_script(&[]));
    let h = env.start().await;
    let c = env.client(&h).await;

    let mut p = auto_params(&env);
    p.account = Some("claude-a".into());
    let r = spawn(&c, p).await;
    assert_eq!(r.state, RunState::Failed, "{r:?}");
    assert_eq!(r.error_kind, Some(ErrorKind::Quota));
    let v = view(&c, &r.run_id).await;
    assert!(events(&v, "failover").is_empty());
    assert_eq!(env.store().list_attempts(&r.run_id, 10).unwrap().len(), 1);
    assert!(env.launches("claude-b").is_empty());
    h.shutdown().await;
}

#[tokio::test]
async fn failover_is_bounded() {
    let env = routed_env();
    // Five accounts that all hit their limit: the run moves three times, then fails.
    for n in ["a", "b", "c", "d", "e"] {
        env.account(&format!("claude-{n}"), 2, &quota_script());
    }
    let h = env.start().await;
    let c = env.client(&h).await;
    let r = spawn(&c, auto_params(&env)).await;
    assert_eq!(r.state, RunState::Failed, "{r:?}");
    let v = view(&c, &r.run_id).await;
    assert_eq!(events(&v, "failover").len(), 3);
    assert_eq!(env.store().list_attempts(&r.run_id, 10).unwrap().len(), 4);
    h.shutdown().await;
}

// The agy tests below set up several agy accounts. macOS allows one enabled agy account
// that uses the real ~/.gemini (ADR-0005, SPEC 6.4), so they run on Linux only.

/// An agy that prints its eligibility failure and exits during startup, before `init`.
#[cfg(target_os = "linux")]
fn agy_ineligible_script() -> String {
    script(&[
        json!({"expect_stdin_contains": PROMPT}),
        json!({"stderr": "Eligibility check failed: Your current account is not eligible for Antigravity. Verify your account to continue."}),
        json!({"exit": 1}),
    ])
}

#[cfg(target_os = "linux")]
fn agy_ok_script() -> String {
    script(&[
        json!({"expect_stdin_contains": PROMPT}),
        json!({"stdout": {"event": "init", "conversation_id": "c1", "init": {}}}),
        json!({"stdout": {"event": "result", "result": {
            "conversation_id": "c1", "status": "SUCCESS", "response": "done\n",
            "usage": {"input_tokens": 1, "output_tokens": 1}}}}),
    ])
}

#[cfg(target_os = "linux")]
fn agy_quota_script() -> String {
    script(&[
        json!({"expect_stdin_contains": PROMPT}),
        json!({"stdout": {"event": "init", "conversation_id": "c1", "init": {}}}),
        json!({"stdout": {"event": "result", "result": {
            "conversation_id": "c1", "status": "ERROR",
            "error": "Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 134h12m3s.",
            "usage": {}}}}),
    ])
}

#[cfg(target_os = "linux")]
fn codex_ok_account(env: &Env) {
    use std::os::unix::fs::PermissionsExt;
    let steps = script(&[
        json!({"expect": "initialize", "respond": {"userAgent": "x", "codexHome": "/h",
            "platformFamily": "unix", "platformOs": "linux"}}),
        json!({"expect": "initialized"}),
        json!({"expect": "thread/start", "respond": {"thread": {"id": "01a162ee-5ba3-7400-be98-4eb69d75fead"}}}),
        json!({"expect": "turn/start", "respond": {"turn": {"id": "t1", "status": "inProgress"}}}),
        json!({"send": {"method": "item/completed", "params": {"item": {
            "type": "agentMessage", "id": "m1", "text": "done", "phase": "final_answer"}}}}),
        json!({"send": {"method": "turn/completed", "params": {
            "threadId": "01a162ee-5ba3-7400-be98-4eb69d75fead",
            "turn": {"id": "t1", "status": "completed", "items": []}}}}),
    ]);
    let script_path = env.dir.path().join("codex.jsonl");
    std::fs::write(&script_path, steps).unwrap();
    let bin = env.dir.path().join("codex.sh");
    std::fs::write(
        &bin,
        format!(
            "#!/bin/sh\nexport FAKE_CODEX_SCRIPT={}\nexport FAKE_CODEX_LOG={}\nexec {} \"$@\"\n",
            script_path.display(),
            env.launch_log("codex-a").display(),
            fake_codex().display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    env.account_with_binary("codex-a", "codex", 2, &bin);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn agy_claude_quota_flags_the_model_pool_and_preserves_gemini_cooldown() {
    let mut env = agy_env();
    env.config.router.levels =
        levels(&["agy/claude-sonnet-4-6/thinking", "codex/gpt-6-luna/medium"]);
    env.agy_account("agy-1", 2, &agy_quota_script());
    codex_ok_account(&env);
    let store = env.store();
    let seeded = so_store::FlagRow {
        account: "agy-1".into(),
        pool: "gemini".into(),
        until: chrono::Utc::now() + chrono::Duration::days(30),
        reason: "seeded".into(),
    };
    store.set_flag(&seeded).unwrap();
    let seeded = store.get_flag("agy-1", "gemini").unwrap().unwrap();
    let h = env.start().await;
    let c = env.client(&h).await;

    let r = spawn(&c, auto_params(&env)).await;
    assert_eq!(r.state, RunState::Succeeded, "{r:?}");
    let flag = store
        .get_flag("agy-1", "claude")
        .unwrap()
        .expect("claude quota must flag claude");
    assert!(flag.reason.contains(&r.run_id), "{flag:?}");
    assert_eq!(store.get_flag("agy-1", "gemini").unwrap(), Some(seeded));
    let attempts = store.list_attempts(&r.run_id, 10).unwrap();
    let agy = attempts.iter().find(|a| a.account == "agy-1").unwrap();
    assert_eq!(agy.pool.as_deref(), Some("claude"));
    let route: RouteResult = c
        .call(
            so_core::proto::METHOD_ROUTE,
            so_core::proto::RouteParams {
                prompt: PROMPT.into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(route.choice_id, "codex/gpt-6-luna/medium");
    assert_eq!(route.account, "codex-a");
    assert!(!route.ranked_accounts.iter().any(|a| a == "agy-1"));
    h.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn agy_claude_quota_tries_the_next_account_before_the_next_model() {
    let mut env = agy_env();
    env.config.router.levels =
        levels(&["agy/claude-sonnet-4-6/thinking", "codex/gpt-6-luna/medium"]);
    for name in ["agy-1", "agy-2"] {
        env.agy_account(name, 2, &agy_quota_script());
    }
    codex_ok_account(&env);
    let h = env.start().await;
    let c = env.client(&h).await;
    let r = spawn(&c, auto_params(&env)).await;
    assert_eq!(r.state, RunState::Succeeded, "{r:?}");
    let v = view(&c, &r.run_id).await;
    assert_eq!(v.account.as_deref(), Some("codex-a"));
    let moves = events(&v, "failover");
    assert_eq!(moves.len(), 2, "{:?}", types(&v));
    assert_eq!(moves[0].data["from"], "agy-1");
    assert_eq!(moves[0].data["to"], "agy-2");
    assert_eq!(moves[1].data["from"], "agy-2");
    assert_eq!(moves[1].data["to"], "codex-a");
    for name in ["agy-1", "agy-2"] {
        let flag = env.store().get_flag(name, "claude").unwrap().unwrap();
        assert!(
            flag.until > chrono::Utc::now() + chrono::Duration::hours(134),
            "{flag:?}"
        );
        assert!(
            env.store().get_flag(name, "gemini").unwrap().is_none(),
            "{name}"
        );
    }
    h.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn agy_gemini_quota_flags_only_gemini() {
    let mut env = agy_env();
    env.config.router.levels = levels(&["agy/gemini-3.8-flash-low/low"]);
    env.agy_account("agy-1", 2, &agy_quota_script());
    let h = env.start().await;
    let c = env.client(&h).await;
    let r = spawn(&c, auto_params(&env)).await;
    assert_eq!(r.state, RunState::Failed, "{r:?}");
    assert_eq!(r.error_kind, Some(ErrorKind::Quota));
    let flag = env
        .store()
        .get_flag("agy-1", "gemini")
        .unwrap()
        .expect("gemini quota must flag gemini");
    let expected = chrono::Utc::now() + chrono::Duration::seconds(134 * 3_600 + 12 * 60 + 3);
    assert!(
        (flag.until - expected).num_seconds().abs() < 60,
        "{flag:?} not within 60 s of {expected:?}"
    );
    assert!(env.store().get_flag("agy-1", "claude").unwrap().is_none());
    let attempts = env.store().list_attempts(&r.run_id, 10).unwrap();
    assert_eq!(attempts[0].pool.as_deref(), Some("gemini"));
    h.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn agy_claude_startup_quota_records_and_flags_each_failed_launch_pool() {
    let mut env = agy_env();
    env.config.router.levels =
        levels(&["agy/claude-sonnet-4-6/thinking", "codex/gpt-6-luna/medium"]);
    let startup_quota = script(&[
        json!({"expect_stdin_contains": PROMPT}),
        json!({"stderr": "Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 134h12m3s."}),
        json!({"exit": 1}),
    ]);
    for name in ["agy-1", "agy-2"] {
        env.agy_account(name, 2, &startup_quota);
    }
    codex_ok_account(&env);
    let h = env.start().await;
    let c = env.client(&h).await;
    let r = spawn(&c, auto_params(&env)).await;
    assert_eq!(r.state, RunState::Succeeded, "{r:?}");
    let attempts = env.store().list_attempts(&r.run_id, 10).unwrap();
    let pools: Vec<_> = attempts
        .iter()
        .map(|a| (a.account.as_str(), a.pool.as_deref()))
        .collect();
    assert_eq!(
        pools,
        [
            ("agy-1", Some("claude")),
            ("agy-2", Some("claude")),
            ("codex-a", Some("default"))
        ]
    );
    for name in ["agy-1", "agy-2"] {
        let flag = env.store().get_flag(name, "claude").unwrap().unwrap();
        assert!(
            flag.until > chrono::Utc::now() + chrono::Duration::hours(134),
            "{flag:?}"
        );
        assert!(
            env.store().get_flag(name, "gemini").unwrap().is_none(),
            "{name}"
        );
    }
    h.shutdown().await;
}

#[cfg(target_os = "linux")]
fn agy_env() -> Env {
    let mut env = Env::new();
    env.config.router.levels = levels(&["agy/gemini-3.8-flash-low"]);
    env.config.router.jev.key_env = "SO_ROUTING_TEST_NO_SUCH_KEY".into();
    env
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_startup_exit_with_an_auth_error_flags_the_account_and_fails_over() {
    let env = agy_env();
    env.agy_account("agy-acc2", 2, &agy_ineligible_script());
    env.agy_account("agy-acc3", 2, &agy_ok_script());
    let h = env.start().await;
    let c = env.client(&h).await;

    let r = spawn(&c, auto_params(&env)).await;
    assert_eq!(r.state, RunState::Succeeded, "{r:?}");
    let v = view(&c, &r.run_id).await;
    assert_eq!(v.account.as_deref(), Some("agy-acc3"));
    let f = events(&v, "failover");
    assert_eq!(f.len(), 1, "{:?}", types(&v));
    assert_eq!(f[0].data["from"], "agy-acc2");
    assert_eq!(f[0].data["to"], "agy-acc3");
    assert_eq!(f[0].data["error_kind"], "auth");
    let store = env.store();
    assert!(store.get_flag("agy-acc2", "gemini").unwrap().is_some());
    assert!(store.get_flag("agy-acc3", "gemini").unwrap().is_none());
    assert_eq!(store.count_active_runs_by_account("agy-acc2").unwrap(), 0);
    assert_eq!(store.count_active_runs_by_account("agy-acc3").unwrap(), 0);
    h.shutdown().await;
}

/// A Gemini safety-filter refusal ends the run `failed`/`refused`: no cooldown on the account, no failover (hand-made script from issue #13).
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_gemini_refusal_fails_the_run_as_refused_without_flagging_the_account() {
    let env = agy_env();
    env.agy_account(
        "agy-acc2",
        2,
        &script(&[
            json!({"expect_stdin_contains": PROMPT}),
            json!({"stdout": {"event": "init", "conversation_id": "c1", "init": {}}}),
            json!({"stdout": {"event": "result", "result": {
                "conversation_id": "c1", "status": "SUCCESS",
                "response": "This request was blocked by Gemini's filters. They can occasionally trigger by mistake on safe coding, security, or biology-related queries. Please try rephrasing your prompt.",
                "usage": {}}}}),
        ]),
    );
    let h = env.start().await;
    let c = env.client(&h).await;

    let r = spawn(&c, auto_params(&env)).await;
    assert_eq!(r.state, RunState::Failed, "{r:?}");
    assert_eq!(r.error_kind, Some(ErrorKind::Refused));
    let v = view(&c, &r.run_id).await;
    assert!(events(&v, "failover").is_empty(), "{:?}", types(&v));
    assert!(
        env.store()
            .get_flag("agy-acc2", "gemini")
            .unwrap()
            .is_none()
    );
    h.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_startup_exit_that_fails_everywhere_ends_with_the_classified_kind() {
    let env = agy_env();
    env.agy_account("agy-acc2", 2, &agy_ineligible_script());
    env.agy_account("agy-acc3", 2, &agy_ineligible_script());
    let h = env.start().await;
    let c = env.client(&h).await;

    let r = spawn(&c, auto_params(&env)).await;
    assert_eq!(r.state, RunState::Failed, "{r:?}");
    assert_eq!(r.error_kind, Some(ErrorKind::Auth));
    let store = env.store();
    assert!(store.get_flag("agy-acc2", "gemini").unwrap().is_some());
    assert_eq!(store.count_active_runs_by_account("agy-acc3").unwrap(), 0);
    h.shutdown().await;
}

#[tokio::test]
async fn an_exit_after_start_with_a_limit_on_stderr_fails_over() {
    let env = routed_env();
    let dying = script(&[
        json!({"expect_stdin_contains": PROMPT}),
        json!({"stdout": init_msg()}),
        json!({"stderr": "Claude AI usage limit reached"}),
        json!({"exit": 1}),
    ]);
    env.account("claude-a", 2, &dying);
    env.account("claude-b", 2, &ok_script(&[]));
    let h = env.start().await;
    let c = env.client(&h).await;

    let r = spawn(&c, auto_params(&env)).await;
    assert_eq!(r.state, RunState::Succeeded, "{r:?}");
    let v = view(&c, &r.run_id).await;
    assert_eq!(v.account.as_deref(), Some("claude-b"));
    assert_eq!(events(&v, "failover")[0].data["error_kind"], "quota");
    h.shutdown().await;
}

/// Launch failures are attempts: a run that keeps failing at launch stops after
/// `MAX_FAILOVERS` moves and never tries an account twice.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn launch_failures_are_bounded_and_never_revisit_an_account() {
    let env = agy_env();
    let names = ["agy-acc1", "agy-acc2", "agy-acc3", "agy-acc4", "agy-acc5"];
    for n in names {
        env.agy_account(n, 2, &agy_ineligible_script());
    }
    let h = env.start().await;
    let c = env.client(&h).await;

    let r = spawn(&c, auto_params(&env)).await;
    assert_eq!(r.state, RunState::Failed, "{r:?}");
    assert_eq!(r.error_kind, Some(ErrorKind::Auth));
    let per: Vec<usize> = names.iter().map(|n| env.launches(n).len()).collect();
    assert!(
        per.iter().all(|n| *n <= 1),
        "an account was tried twice: {per:?}"
    );
    // The first run plus MAX_FAILOVERS moves.
    assert_eq!(per.iter().sum::<usize>(), 4, "{per:?}");
    let store = env.store();
    let attempts = store.list_attempts(&r.run_id, 10).unwrap();
    assert_eq!(attempts.len(), 4, "{attempts:?}");
    let outcomes: Vec<_> = attempts.iter().map(|a| a.outcome.as_deref()).collect();
    assert_eq!(
        outcomes,
        [
            Some("failover"),
            Some("failover"),
            Some("failover"),
            Some("failed")
        ]
    );
    // Each launch attempt shows on the timeline.
    let v = view(&c, &r.run_id).await;
    assert_eq!(events(&v, "attempt_started").len(), 4, "{:?}", types(&v));
    // An auth failure flags the account on every pool.
    for a in &attempts {
        for pool in ["gemini", "claude"] {
            assert!(
                store.get_flag(&a.account, pool).unwrap().is_some(),
                "{} {pool}",
                a.account
            );
        }
        assert_eq!(store.count_active_runs_by_account(&a.account).unwrap(), 0);
    }
    h.shutdown().await;
}

/// A launch error that is not the process's own output stays `other`, even when its
/// text mentions words the classifier knows.
#[tokio::test]
async fn a_spawn_error_naming_a_quota_or_login_path_stays_other() {
    use std::os::unix::fs::PermissionsExt;
    for dir_name in ["quota-service", "login"] {
        let env = routed_env();
        env.account("claude-a", 2, &ok_script(&[]));
        env.account("claude-b", 2, &ok_script(&[]));
        // claude-a's binary cannot be executed: its interpreter does not exist.
        let dir = env.dir.path().join(dir_name);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("claude");
        std::fs::write(&bin, "#!/nonexistent/interpreter\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let file = env.paths.account_file("claude-a");
        let text = std::fs::read_to_string(&file).unwrap();
        let text: String = text
            .lines()
            .map(|l| {
                if l.starts_with("binary") {
                    format!("binary = \"{}\"\n", bin.display())
                } else {
                    format!("{l}\n")
                }
            })
            .collect();
        std::fs::write(&file, text).unwrap();
        let h = env.start().await;
        let c = env.client(&h).await;

        let r = spawn(&c, auto_params(&env)).await;
        assert_eq!(r.state, RunState::Failed, "{dir_name}: {r:?}");
        assert_eq!(r.error_kind, Some(ErrorKind::Other), "{dir_name}");
        let v = view(&c, &r.run_id).await;
        assert!(events(&v, "failover").is_empty(), "{dir_name}");
        let store = env.store();
        assert!(store.get_flag("claude-a", "default").unwrap().is_none());
        assert!(env.launches("claude-b").is_empty());
        h.shutdown().await;
    }
}

#[tokio::test]
async fn stderr_of_a_clean_exit_is_not_a_limit() {
    let env = routed_env();
    let quiet = script(&[
        json!({"expect_stdin_contains": PROMPT}),
        json!({"stdout": init_msg()}),
        json!({"stderr": "Claude AI usage limit reached"}),
        json!({"exit": 0}),
    ]);
    env.account("claude-a", 2, &quiet);
    env.account("claude-b", 2, &ok_script(&[]));
    let h = env.start().await;
    let c = env.client(&h).await;

    let r = spawn(&c, auto_params(&env)).await;
    let v = view(&c, &r.run_id).await;
    assert!(events(&v, "failover").is_empty(), "{:?}", types(&v));
    assert!(
        env.store()
            .get_flag("claude-a", "default")
            .unwrap()
            .is_none()
    );
    h.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn cancelling_during_a_failing_launch_leaves_no_open_attempt() {
    let env = agy_env();
    env.agy_account("agy-acc2", 2, &agy_ineligible_script());
    let h = env.start().await;
    let c = env.client(&h).await;
    h.state()
        .runs
        .set_launch_delay(std::time::Duration::from_millis(600));

    let mut p = auto_params(&env);
    p.wait = false;
    let r = spawn(&c, p).await;
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    let _: RunView = c
        .call(
            METHOD_CANCEL_AGENT,
            RunRef {
                run: r.run_id.clone(),
            },
        )
        .await
        .unwrap();
    // The launch fails after the cancel.
    tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
    let v = view(&c, &r.run_id).await;
    assert_eq!(v.state, RunState::Cancelled, "{:?}", types(&v));
    let attempts = env.store().list_attempts(&r.run_id, 10).unwrap();
    assert!(
        attempts.iter().all(|a| a.ended_at.is_some()),
        "open attempt left behind: {attempts:?}"
    );
    h.shutdown().await;
}

/// An `opencode serve` that comes up and then answers every request but the health
/// probe with HTTP 429.
fn fake_opencode_429(env: &Env, name: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = env.dir.path().join(format!("{name}-opencode.py"));
    let body = format!(
        r#"#!/usr/bin/python3
import http.server, json, sys
with open({log:?}, "a") as f:
    f.write(json.dumps({{"argv": sys.argv[1:]}}) + "\n")
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def _do(self):
        if self.path.startswith("/api/info"):
            code, body = 200, b'{{"version":"2.4.2"}}'
        else:
            code, body = 429, b'{{"error":"too many requests"}}'
        self.send_response(code)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    do_GET = do_POST = do_PUT = do_PATCH = do_DELETE = _do
srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
print("opencode server listening on http://127.0.0.1:%d" % srv.server_address[1], flush=True)
srv.serve_forever()
"#,
        log = env.launch_log(name).display().to_string()
    );
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[tokio::test]
async fn an_opencode_http_429_at_launch_fails_over() {
    if !std::path::Path::new("/usr/bin/python3").exists() {
        return;
    }
    let mut env = Env::new();
    env.config.router.levels = levels(&["opencode/opencode/fake-model"]);
    env.config.router.jev.key_env = "SO_ROUTING_TEST_NO_SUCH_KEY".into();
    for n in ["oc-a", "oc-b"] {
        let bin = fake_opencode_429(&env, n);
        env.account_with_binary(n, "opencode", 2, &bin);
    }
    let h = env.start().await;
    let c = env.client(&h).await;

    let r = spawn(&c, auto_params(&env)).await;
    assert_eq!(r.state, RunState::Failed, "{r:?}");
    assert_eq!(r.error_kind, Some(ErrorKind::RateLimit));
    // The first launch failed with a 429 and the run moved to the second account.
    let store = env.store();
    let outcomes: Vec<_> = store
        .list_attempts(&r.run_id, 10)
        .unwrap()
        .iter()
        .map(|a| (a.account.clone(), a.outcome.clone()))
        .collect();
    assert_eq!(
        outcomes,
        [
            ("oc-a".to_string(), Some("failover".to_string())),
            ("oc-b".to_string(), Some("failed".to_string()))
        ]
    );
    for n in ["oc-a", "oc-b"] {
        assert_eq!(env.launches(n).len(), 1, "{n}");
        assert!(store.get_flag(n, "default").unwrap().is_some(), "{n}");
    }
    h.shutdown().await;
}

/// Two choices and a key, so the decider is asked; its endpoint refuses connections.
fn unreachable_decider_env() -> Env {
    let mut env = Env::new();
    env.config.router.levels = levels(&[&claude("claude-sonnet-5-5"), &claude("claude-haiku-5-5")]);
    let key = env.dir.path().join("jev.env");
    std::fs::write(&key, "SO_ROUTING_TEST_DECIDER_KEY=sk-test-secret\n").unwrap();
    env.config.router.jev.key_env = "SO_ROUTING_TEST_DECIDER_KEY".into();
    env.config.router.jev.key_file = Some(key.to_string_lossy().into_owned());
    env.config.router.jev.endpoint = "http://127.0.0.1:1/decisions".into();
    env
}

#[tokio::test]
async fn auto_spawn_with_an_unreachable_decider_errors_and_inserts_no_run() {
    let env = unreachable_decider_env();
    env.account("claude-a", 2, &ok_script(&[]));
    let h = env.start().await;
    let c = env.client(&h).await;

    let err = c
        .call::<_, Value>(so_core::proto::METHOD_SPAWN_AGENT, auto_params(&env))
        .await
        .unwrap_err();
    let so_supervisor::ClientError::Rpc(e) = err else {
        panic!("expected an rpc error, got {err:?}");
    };
    assert_eq!(e.code, so_core::proto::DECIDER_UNREACHABLE);
    assert!(e.message.contains("decider unreachable"), "{}", e.message);
    assert!(e.message.contains("typesafe/jev-1.14"), "{}", e.message);
    assert!(!e.message.contains("sk-test-secret"), "{}", e.message);

    let store = env.store();
    let runs: usize = store
        .list_sessions(so_store::SessionFilter::All, 100)
        .unwrap()
        .iter()
        .map(|s| store.list_runs_by_session(&s.id, 100).unwrap().len())
        .sum();
    assert_eq!(runs, 0, "no run is inserted");
    assert!(env.launches("claude-a").is_empty());

    // The same call with the opt-out degrades to the heuristic and spawns.
    h.shutdown().await;
    let mut env = unreachable_decider_env();
    env.config.router.jev.on_unreachable = so_core::config::OnUnreachable::Heuristic;
    env.account("claude-a", 2, &ok_script(&[]));
    let h = env.start().await;
    let c = env.client(&h).await;
    let r = spawn(&c, auto_params(&env)).await;
    assert_eq!(r.state, RunState::Succeeded, "{r:?}");
    h.shutdown().await;
}

/// A decider on a loopback port: the first `ok_hits` requests get a valid answer that picks
/// `claude-x`, every later one gets HTTP 404 (the model is gone). Returns the endpoint and
/// the number of requests served so far.
async fn flaky_decider(ok_hits: usize) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/decisions", l.local_addr().unwrap());
    let counter = hits.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                return;
            };
            let n = counter.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                // Read the whole request: headers, then Content-Length bytes.
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                loop {
                    let Ok(k) = s.read(&mut chunk).await else {
                        return;
                    };
                    if k == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..k]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let len = text[..end]
                            .lines()
                            .find_map(|l| {
                                l.to_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if buf.len() >= end + 4 + len {
                            break;
                        }
                    }
                }
                let (status, body) = if n < ok_hits {
                    (
                        "200 OK",
                        json!({"answers": {"complexity": {"type": "score", "score": 2.0,
                            "confidence": 0.95,
                            "probabilities": {"0": 0.0, "1": 0.0, "2": 0.95, "3": 0.05, "4": 0.0},
                            "legend": {}}}})
                        .to_string(),
                    )
                } else {
                    ("404 Not Found", "{}".to_string())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            });
        }
    });
    (url, hits)
}

fn outage_env(endpoint: &str, key_tag: &str) -> Env {
    let mut env = Env::new();
    env.config.router.levels = levels(&[
        "agy/gemini-3.8-flash-low",
        &claude("claude-sonnet-5-5"),
        &claude("claude-haiku-5-5"),
    ]);
    let key = env.dir.path().join("jev.env");
    std::fs::write(&key, format!("{key_tag}=sk-test-secret\n")).unwrap();
    env.config.router.jev.key_env = key_tag.into();
    env.config.router.jev.key_file = Some(key.to_string_lossy().into_owned());
    env.config.router.jev.endpoint = endpoint.into();
    env
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_failover_during_a_decider_outage_degrades_to_the_heuristic() {
    use std::sync::atomic::Ordering;
    let (url, hits) = flaky_decider(0).await;
    let env = outage_env(&url, "SO_OUTAGE_FAILOVER_KEY");
    // The agy account fails at startup; claude is a last resort and is only routed to once
    // agy has been tried, which is when the decider (down) is asked to choose.
    env.agy_account("agy-acc2", 2, &agy_ineligible_script());
    env.account("claude-a", 2, &ok_script(&[]));
    let h = env.start().await;
    let c = env.client(&h).await;

    let r = spawn(&c, auto_params(&env)).await;
    assert_eq!(r.state, RunState::Succeeded, "{r:?}");
    let v = view(&c, &r.run_id).await;
    assert_eq!(v.account.as_deref(), Some("claude-a"));
    assert_eq!(events(&v, "failover").len(), 1, "{:?}", types(&v));
    // The move is recorded as a heuristic decision that names the outage.
    let moved = events(&v, "route_decision");
    let last: RouteResult = serde_json::from_value(moved.last().unwrap().data.clone()).unwrap();
    assert_eq!(last.source, RouteSource::Heuristic);
    let why = moved.last().unwrap().data["fallback_reason"]
        .as_str()
        .unwrap();
    assert!(why.contains("decider unreachable"), "{why}");
    // The decider was asked once for the move: the primary model, then the fallback.
    let n = hits.load(Ordering::SeqCst);
    assert!((1..=2).contains(&n), "decider hits: {n}");
    h.shutdown().await;
}

#[tokio::test]
async fn a_queued_reroute_during_a_decider_outage_degrades_to_the_heuristic() {
    use std::sync::atomic::Ordering;
    // The decider is down from the start. An answer it gave earlier would be reused from the
    // decision cache, so the outage has to cover the spawn too (it degrades by opt-out).
    let (url, hits) = flaky_decider(0).await;
    let mut env = outage_env(&url, "SO_OUTAGE_QUEUE_KEY");
    env.config.router.jev.on_unreachable = so_core::config::OnUnreachable::Heuristic;
    env.config.router.levels[0]
        .models
        .retain(|m| m.harness == Harness::Claude);
    env.account("claude-a", 1, &idle_script());
    env.account("claude-b", 1, &idle_script());
    let h = env.start().await;
    let c = env.client(&h).await;
    let hold = |acct: &str| {
        let mut p = env.spawn_params(acct);
        p.isolation = Some(Isolation::None);
        p
    };
    let r1 = spawn(&c, hold("claude-a")).await;
    let r2 = spawn(&c, hold("claude-b")).await;
    wait_state(&c, &r1.run_id, RunState::Running).await;
    wait_state(&c, &r2.run_id, RunState::Running).await;

    let mut p = auto_params(&env);
    p.wait = false;
    let q = spawn(&c, p).await;
    assert_eq!(q.state, RunState::Queued);
    let spawn_hits = hits.load(Ordering::SeqCst);
    assert!((1..=2).contains(&spawn_hits), "decider hits: {spawn_hits}");
    let first = view(&c, &q.run_id).await.account.unwrap();
    let (stay, free) = if first == "claude-a" {
        (r1.run_id.clone(), r2.run_id.clone())
    } else {
        (r2.run_id.clone(), r1.run_id.clone())
    };
    let other = if first == "claude-a" {
        "claude-b"
    } else {
        "claude-a"
    };

    let _: RunView = c
        .call(METHOD_CANCEL_AGENT, RunRef { run: free })
        .await
        .unwrap();
    wait_state(&c, &q.run_id, RunState::Running).await;
    let v = view(&c, &q.run_id).await;
    assert_eq!(v.account.as_deref(), Some(other));
    let ev = events(&v, "route_decision");
    assert!(ev.len() >= 2, "spawn and reroute decisions: {}", ev.len());
    let why = ev.last().unwrap().data["fallback_reason"]
        .as_str()
        .unwrap_or("");
    assert!(why.contains("decider unreachable"), "{why}");
    let n = hits.load(Ordering::SeqCst);
    // The reroute asks once more (primary, then fallback) and does not retry within itself.
    assert!(
        (spawn_hits + 1..=spawn_hits + 2).contains(&n),
        "decider hits: {n}"
    );
    for r in [q.run_id, stay] {
        let _: RunView = c
            .call(METHOD_CANCEL_AGENT, RunRef { run: r })
            .await
            .unwrap();
    }
    h.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_queued_reroute_reuses_the_cached_decider_answer() {
    use std::sync::atomic::Ordering;
    // The decider answers every request, so the reroute can only be a cache hit if no new one
    // is made.
    let (url, hits) = flaky_decider(usize::MAX).await;
    let mut env = outage_env(&url, "SO_CACHE_QUEUE_KEY");
    env.config.router.levels[0]
        .models
        .retain(|m| m.harness == Harness::Claude);
    env.account("claude-a", 1, &idle_script());
    env.account("claude-b", 1, &idle_script());
    let h = env.start().await;
    let c = env.client(&h).await;
    let hold = |acct: &str| {
        let mut p = env.spawn_params(acct);
        p.isolation = Some(Isolation::None);
        p
    };
    let r1 = spawn(&c, hold("claude-a")).await;
    let r2 = spawn(&c, hold("claude-b")).await;
    wait_state(&c, &r1.run_id, RunState::Running).await;
    wait_state(&c, &r2.run_id, RunState::Running).await;

    let mut p = auto_params(&env);
    p.wait = false;
    let q = spawn(&c, p).await;
    assert_eq!(q.state, RunState::Queued);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let first = view(&c, &q.run_id).await.account.unwrap();
    let (stay, free) = if first == "claude-a" {
        (r1.run_id.clone(), r2.run_id.clone())
    } else {
        (r2.run_id.clone(), r1.run_id.clone())
    };
    let other = if first == "claude-a" {
        "claude-b"
    } else {
        "claude-a"
    };

    let _: RunView = c
        .call(METHOD_CANCEL_AGENT, RunRef { run: free })
        .await
        .unwrap();
    wait_state(&c, &q.run_id, RunState::Running).await;
    let v = view(&c, &q.run_id).await;
    assert_eq!(v.account.as_deref(), Some(other));
    let ev = events(&v, "route_decision");
    assert!(ev.len() >= 2, "spawn and reroute decisions: {}", ev.len());
    let first_d: RouteResult = serde_json::from_value(ev[0].data.clone()).unwrap();
    let last_d: RouteResult = serde_json::from_value(ev.last().unwrap().data.clone()).unwrap();
    assert!(!first_d.decider_cached);
    assert_eq!(last_d.source, RouteSource::Jev);
    assert!(last_d.decider_cached, "{last_d:?}");
    assert_eq!(hits.load(Ordering::SeqCst), 1, "the reroute asked again");
    for r in [q.run_id, stay] {
        let _: RunView = c
            .call(METHOD_CANCEL_AGENT, RunRef { run: r })
            .await
            .unwrap();
    }
    h.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn agy_thinking_variant_model_with_an_effort_is_refused_before_launch() {
    let env = agy_env();
    env.agy_account("agy-acc2", 2, &agy_ok_script());
    let h = env.start().await;
    let c = env.client(&h).await;

    let mut p = auto_params(&env);
    p.harness = Some("agy".into());
    p.model = Some("claude-sonnet-4-6".into());
    p.effort = Some("high".into());
    let err = c
        .call::<_, Value>(so_core::proto::METHOD_SPAWN_AGENT, p)
        .await
        .unwrap_err();
    match err {
        so_supervisor::ClientError::Rpc(r) => {
            assert_eq!(r.code, so_core::proto::INVALID_PARAMS);
            assert!(r.message.contains("claude-sonnet-4-6"), "{}", r.message);
        }
        other => panic!("{other:?}"),
    }
    assert!(env.launches("agy-acc2").is_empty());

    // The thinking hint passes and launches without --effort.
    let mut p = auto_params(&env);
    p.harness = Some("agy".into());
    p.model = Some("claude-sonnet-4-6".into());
    p.effort = Some("thinking".into());
    let r = spawn(&c, p).await;
    assert_eq!(r.state, RunState::Succeeded, "{r:?}");
    let argv = env.launches("agy-acc2").pop().unwrap();
    assert!(!argv.iter().any(|a| a == "--effort"), "{argv:?}");
    h.shutdown().await;
}

const OC_SESSION: &str =
    include_str!("../../so-harness/tests/fixtures/opencode/v2/session-create.response.json");

/// An `opencode serve` that takes the prompt and then reports a `provider.no-route`
/// `session.execution.failed` on its event stream, as opencode v2 does for a model it lacks.
fn model_missing_opencode(env: &Env, name: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let session_id = serde_json::from_str::<Value>(OC_SESSION).unwrap()["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let events: Vec<String> = vec![
        format!(
            "data: {}",
            serde_json::json!({
                "id": "evt_1",
                "type": "session.execution.started",
                "data": {"sessionID": session_id}
            })
        ),
        format!(
            "data: {}",
            serde_json::json!({
                "id": "evt_2",
                "type": "session.execution.failed",
                "data": {
                    "sessionID": session_id,
                    "error": {
                        "type": "provider.no-route",
                        "message": "Model unavailable: opencode/missing"
                    }
                }
            })
        ),
    ];
    let path = env.dir.path().join(format!("{name}-opencode.py"));
    let body = format!(
        r#"#!/usr/bin/python3
import http.server, json, sys, threading, time
with open({log:?}, "a") as f:
    f.write(json.dumps({{"argv": sys.argv[1:]}}) + "\n")
SESSION = {session:?}
EVENTS = json.loads({events:?})
prompted = threading.Event()
class H(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *a): pass
    def _send(self, code, body=b"", ctype="application/json"):
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def do_GET(self):
        if self.path.startswith("/api/event"):
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            self.wfile.write(b'data: {{"type":"server.connected","data":{{}}}}\n\n')
            self.wfile.flush()
            prompted.wait()
            for e in EVENTS:
                self.wfile.write(e.encode() + b"\n\n")
                self.wfile.flush()
            time.sleep(60)
        elif self.path.startswith("/api/session/active"):
            self._send(200, b'{{"data":{{}}}}')
        else:
            self._send(200, b'{{"version":"2.4.2"}}')
    def do_POST(self):
        n = int(self.headers.get("Content-Length") or 0)
        self.rfile.read(n)
        if self.path == "/api/session":
            self._send(200, SESSION.encode())
        else:
            prompted.set()
            self._send(200, b'{{"data":{{}}}}')
    do_PUT = do_PATCH = do_DELETE = do_POST
srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
srv.daemon_threads = True
print("opencode server listening on http://127.0.0.1:%d" % srv.server_address[1], flush=True)
srv.serve_forever()
"#,
        log = env.launch_log(name).display().to_string(),
        session = OC_SESSION,
        events = serde_json::to_string(&events).unwrap(),
    );
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn opencode_env(refs: &[&str]) -> Env {
    let mut env = Env::new();
    env.config.router.levels = levels(refs);
    env.config.router.jev.key_env = "SO_ROUTING_TEST_NO_SUCH_KEY".into();
    for n in ["oc-a", "oc-b"] {
        let bin = model_missing_opencode(&env, n);
        env.account_with_binary(n, "opencode", 2, &bin);
    }
    env
}

fn two_choices_env() -> Env {
    let mut env = routed_env();
    env.config.router.levels = levels(&[&claude("claude-sonnet-5-5"), &claude("claude-haiku-5-5")]);
    env
}

/// The choice of each route decision of a run, in order.
fn decided_choices(v: &RunView) -> Vec<String> {
    events(v, "route_decision")
        .iter()
        .map(|e| {
            serde_json::from_value::<RouteResult>(e.data.clone())
                .unwrap()
                .choice_id
        })
        .collect()
}

#[tokio::test]
async fn a_config_error_fails_over_to_another_choice_and_spares_the_account() {
    if !std::path::Path::new("/usr/bin/python3").exists() {
        return;
    }
    let env = opencode_env(&["opencode/opencode/one", "opencode/opencode/two"]);
    let h = env.start().await;
    let c = env.client(&h).await;

    let r = spawn(&c, auto_params(&env)).await;
    assert_eq!(r.state, RunState::Failed, "{r:?}");
    assert_eq!(r.error_kind, Some(ErrorKind::Config));
    let v = view(&c, &r.run_id).await;
    let f = events(&v, "failover");
    assert!(!f.is_empty(), "{:?}", types(&v));
    assert_eq!(f[0].data["error_kind"], "config");
    let choices = decided_choices(&v);
    assert!(choices.len() >= 2, "{choices:?}");
    assert_ne!(
        choices[0], choices[1],
        "the failed choice must not be retried"
    );
    // The accounts did nothing wrong: no cooldown on either.
    let store = env.store();
    for n in ["oc-a", "oc-b"] {
        assert!(store.get_flag(n, "default").unwrap().is_none(), "{n}");
    }
    h.shutdown().await;
}

#[tokio::test]
async fn a_quota_error_still_prefers_the_same_choice() {
    let env = two_choices_env();
    env.account("claude-a", 2, &quota_script());
    env.account("claude-b", 2, &ok_script(&[]));
    let h = env.start().await;
    let c = env.client(&h).await;

    let r = spawn(&c, auto_params(&env)).await;
    assert_eq!(r.state, RunState::Succeeded, "{r:?}");
    let choices = decided_choices(&view(&c, &r.run_id).await);
    assert_eq!(choices.len(), 2, "{choices:?}");
    assert_eq!(choices[0], choices[1]);
    h.shutdown().await;
}

#[tokio::test]
async fn a_config_error_on_a_pinned_model_fails_at_once() {
    if !std::path::Path::new("/usr/bin/python3").exists() {
        return;
    }
    let env = opencode_env(&["opencode/opencode/one"]);
    let h = env.start().await;
    let c = env.client(&h).await;

    let mut p = auto_params(&env);
    p.harness = Some("opencode".into());
    p.model = Some("opencode/gone".into());
    let r = spawn(&c, p).await;
    assert_eq!(r.state, RunState::Failed, "{r:?}");
    assert_eq!(r.error_kind, Some(ErrorKind::Config));
    let v = view(&c, &r.run_id).await;
    assert!(events(&v, "failover").is_empty(), "{:?}", types(&v));
    assert_eq!(env.launches("oc-a").len() + env.launches("oc-b").len(), 1);
    for n in ["oc-a", "oc-b"] {
        assert!(env.store().get_flag(n, "default").unwrap().is_none(), "{n}");
    }
    h.shutdown().await;
}

/// A harness pin with no model and no matching choice runs on a synthetic choice whose id is the harness name.
#[tokio::test]
async fn a_config_error_on_a_harness_only_pin_fails_at_once() {
    if !std::path::Path::new("/usr/bin/python3").exists() {
        return;
    }
    let env = opencode_env(&[]);
    let h = env.start().await;
    let c = env.client(&h).await;

    let mut p = auto_params(&env);
    p.harness = Some("opencode".into());
    let r = spawn(&c, p).await;
    assert_eq!(r.state, RunState::Failed, "{r:?}");
    assert_eq!(r.error_kind, Some(ErrorKind::Config));
    let v = view(&c, &r.run_id).await;
    assert!(events(&v, "failover").is_empty(), "{:?}", types(&v));
    assert_eq!(env.launches("oc-a").len() + env.launches("oc-b").len(), 1);
    h.shutdown().await;
}

#[tokio::test]
async fn two_routes_of_the_same_prompt_ask_the_decider_once() {
    use std::sync::atomic::Ordering;
    let (url, hits) = flaky_decider(usize::MAX).await;
    let mut env = unreachable_decider_env();
    env.config.router.jev.endpoint = url;
    env.account("claude-a", 2, &ok_script(&[]));
    let h = env.start().await;
    let c = env.client(&h).await;

    let route = |prompt: &'static str| {
        let c = &c;
        async move {
            c.call::<_, RouteResult>("route", json!({"prompt": prompt}))
                .await
                .unwrap()
        }
    };
    let a = route("refactor the scheduler").await;
    let b = route("refactor the scheduler").await;
    assert_eq!(a.source, RouteSource::Jev, "{a:?}");
    assert!(!a.decider_cached);
    assert!(b.decider_cached);
    assert_eq!(b.usage, Default::default());
    assert_eq!(b.complexity, a.complexity);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    route("a different prompt").await;
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    h.shutdown().await;
}
