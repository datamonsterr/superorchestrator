//! `spawn_agent`, `wait_agent`, `get_run`, `cancel_agent` and `join_run`.

use std::sync::Arc;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::Value;
use so_core::proto::{
    EmptyParams, GetRunParams, INVALID_PARAMS, INVALID_REQUEST, METHOD_ACCEPT_RUN,
    METHOD_ASK_PARENT, METHOD_CANCEL_AGENT, METHOD_CANCEL_WORKFLOW, METHOD_FORK_AGENT,
    METHOD_GET_RUN, METHOD_JOIN_RUN, METHOD_READ_MESSAGES, METHOD_REJECT_RUN,
    METHOD_REPORT_PROGRESS, METHOD_RUN_WORKFLOW, METHOD_SEND_MESSAGE, METHOD_SPAWN_AGENT,
    METHOD_WAIT_AGENT, METHOD_WORKFLOW_STATUS, RpcError, RunRef, SpawnParams, SpawnResult,
    WaitParams, WaitResult, WorkflowStatusParams,
};
use so_core::{Checkpoint, RunState};

use super::view::{DiffMode, WaitMode};
use super::{RunManager, WaitOutcome};
use crate::dispatch::{ConnCtx, internal};
use crate::server::SupervisorState;

/// `wait_agent` without `timeout_ms`.
const DEFAULT_WAIT: Duration = Duration::from_secs(600);

fn params<T: DeserializeOwned>(v: Value) -> Result<T, RpcError> {
    serde_json::from_value(v)
        .map_err(|e| RpcError::new(INVALID_PARAMS, format!("invalid params: {e}")))
}

// Checkpoint errors use INVALID_REQUEST even when the value has the wrong JSON shape.
fn spawn_params(mut v: Value) -> Result<SpawnParams, RpcError> {
    let checkpoints: Option<Vec<Checkpoint>> = v
        .as_object_mut()
        .and_then(|fields| fields.remove("checkpoints"))
        .map(|value| {
            if !value
                .as_array()
                .is_some_and(|list| list.iter().all(Value::is_object))
            {
                return Err(RpcError::new(
                    INVALID_REQUEST,
                    "checkpoints must be an array of objects",
                ));
            }
            serde_json::from_value(value)
                .map_err(|e| RpcError::new(INVALID_REQUEST, format!("invalid checkpoints: {e}")))
        })
        .transpose()?;
    let mut p: SpawnParams = params(v)?;
    p.checkpoints = checkpoints;
    Ok(p)
}

fn json<T: serde::Serialize>(v: T) -> Result<Value, RpcError> {
    serde_json::to_value(v).map_err(internal)
}

pub(super) fn register(state: &Arc<SupervisorState>) {
    let runs = state.runs.clone();

    let m = runs.clone();
    state.router.register(METHOD_SPAWN_AGENT, move |ctx, p| {
        let m = m.clone();
        async move { spawn_agent(&m, ctx, spawn_params(p)?).await }
    });
    let m = runs.clone();
    state.router.register(METHOD_WAIT_AGENT, move |ctx, p| {
        let m = m.clone();
        async move { wait_agent(&m, ctx, params(p)?).await }
    });
    let m = runs.clone();
    state.router.register(METHOD_GET_RUN, move |ctx, p| {
        let m = m.clone();
        async move {
            let r: GetRunParams = params(p)?;
            let row = m.resolve_run(&r.run).await?;
            m.authorize_run_or_inspect(&ctx, &row).await?;
            // `diff` keeps the full patch; `diff_stat` is the cheap stat-only summary.
            let mode = if r.diff {
                DiffMode::Full
            } else if r.diff_stat {
                DiffMode::Stat
            } else {
                DiffMode::None
            };
            json(m.run_view_with(row, mode).await?)
        }
    });
    let m = runs.clone();
    state.router.register(METHOD_CANCEL_AGENT, move |ctx, p| {
        let m = m.clone();
        async move {
            let r: RunRef = params(p)?;
            let row = m.resolve_run(&r.run).await?;
            m.authorize_run_or_inspect(&ctx, &row).await?;
            m.cancel(&row.id).await?;
            let row = m.resolve_run(&row.id).await?;
            json(m.run_view(row).await?)
        }
    });
    let m = runs.clone();
    state.router.register(METHOD_JOIN_RUN, move |ctx, p| {
        let m = m.clone();
        async move {
            let r: RunRef = params(p)?;
            let row = m.resolve_run(&r.run).await?;
            m.authorize_run_or_inspect(&ctx, &row).await?;
            json(m.join_run(row).await?)
        }
    });
    let m = runs.clone();
    state.router.register(METHOD_SEND_MESSAGE, move |ctx, p| {
        let m = m.clone();
        async move { json(m.send_message(&ctx, params(p)?).await?) }
    });
    let m = runs.clone();
    state.router.register(METHOD_READ_MESSAGES, move |ctx, p| {
        let m = m.clone();
        async move {
            let _: EmptyParams = params(p)?;
            json(m.read_messages(&ctx).await?)
        }
    });
    let m = runs.clone();
    state
        .router
        .register(METHOD_REPORT_PROGRESS, move |ctx, p| {
            let m = m.clone();
            async move { json(m.report_progress(&ctx, params(p)?).await?) }
        });
    let m = runs.clone();
    state.router.register(METHOD_ASK_PARENT, move |ctx, p| {
        let m = m.clone();
        async move { json(m.ask_parent(&ctx, params(p)?).await?) }
    });
    let m = runs.clone();
    state.router.register(METHOD_ACCEPT_RUN, move |ctx, p| {
        let m = m.clone();
        async move { json(m.accept_run(&ctx, params(p)?).await?) }
    });
    let m = runs.clone();
    state.router.register(METHOD_REJECT_RUN, move |ctx, p| {
        let m = m.clone();
        async move { json(m.reject_run(&ctx, params(p)?).await?) }
    });
    let m = runs.clone();
    state.router.register(METHOD_FORK_AGENT, move |ctx, p| {
        let m = m.clone();
        async move { json(m.fork_run(&ctx, params(p)?).await?) }
    });
    let m = runs.clone();
    state.router.register(METHOD_RUN_WORKFLOW, move |ctx, p| {
        let m = m.clone();
        async move { json(m.run_workflow(&ctx, params(p)?).await?) }
    });
    let m = runs.clone();
    state
        .router
        .register(METHOD_CANCEL_WORKFLOW, move |ctx, p| {
            let m = m.clone();
            async move {
                let r: WorkflowStatusParams = params(p)?;
                m.authorize_workflow_or_inspect(&ctx, &r.id).await?;
                json(m.cancel_workflow(&r.id).await?)
            }
        });
    let m = runs;
    state
        .router
        .register(METHOD_WORKFLOW_STATUS, move |ctx, p| {
            let m = m.clone();
            async move {
                let r: WorkflowStatusParams = params(p)?;
                m.authorize_workflow_or_inspect(&ctx, &r.id).await?;
                json(m.workflow_status(&r.id).await?)
            }
        });
}

async fn spawn_agent(m: &RunManager, ctx: ConnCtx, p: SpawnParams) -> Result<Value, RpcError> {
    let wait = p.wait;
    // Subscribe first, so no event of the new run is missed.
    let mut sub = ctx
        .session_id
        .as_ref()
        .filter(|_| wait)
        .map(|s| m.subscribe(std::slice::from_ref(s), None));
    let (run_id, warnings) = m.spawn(&ctx, p).await?;
    if let Some(sub) = sub.as_mut() {
        m.wait_runs(
            &ctx,
            std::slice::from_ref(&run_id),
            sub,
            Some(so_core::MAX_WAIT),
            WaitMode::Finish,
        )
        .await?;
    }
    let row = m.resolve_run(&run_id).await?;
    let finished = wait && (row.state.is_terminal() || row.state == RunState::PendingReview);
    json(SpawnResult {
        run_id,
        state: row.state,
        result: finished.then(|| RunManager::result_of(&row)).flatten(),
        warnings,
        error_kind: finished.then_some(row.error_kind).flatten(),
    })
}

fn wait_timeout(timeout_ms: Option<u64>) -> Duration {
    timeout_ms
        .map_or(DEFAULT_WAIT, Duration::from_millis)
        .min(so_core::MAX_WAIT)
}

async fn wait_agent(m: &RunManager, ctx: ConnCtx, p: WaitParams) -> Result<Value, RpcError> {
    if p.runs.is_empty() {
        return Err(RpcError::new(INVALID_PARAMS, "runs must not be empty"));
    }
    let mut ids = Vec::new();
    let mut sessions: Vec<String> = Vec::new();
    for r in &p.runs {
        let row = m.resolve_run(r).await?;
        m.authorize_run_or_inspect(&ctx, &row).await?;
        if !sessions.contains(&row.session_id) {
            sessions.push(row.session_id.clone());
        }
        ids.push(row.id);
    }
    let mut sub = m.subscribe(&sessions, Some(&ids));
    let timeout = wait_timeout(p.timeout_ms);
    let mode = if p.include_progress {
        WaitMode::Update
    } else {
        WaitMode::Quiet
    };
    let WaitOutcome {
        finished,
        updates,
        timed_out,
    } = {
        // A run that blocks on its own children is `waiting`, and is not stall-checked.
        let guard = match &ctx.run_id {
            Some(id) => Some(m.begin_wait(id, false).await),
            None => None,
        };
        let r = m.wait_runs(&ctx, &ids, &mut sub, Some(timeout), mode).await;
        if let Some(g) = guard {
            g.end().await;
        }
        r?
    };
    json(WaitResult {
        finished,
        updates,
        timed_out,
    })
}

#[cfg(test)]
mod wait_limit_tests {
    use super::*;

    #[test]
    fn clamps_wait_timeout() {
        assert_eq!(wait_timeout(None), DEFAULT_WAIT);
        assert_eq!(wait_timeout(Some(25)), Duration::from_millis(25));
        assert_eq!(wait_timeout(Some(u64::MAX)), so_core::MAX_WAIT);
    }
}
