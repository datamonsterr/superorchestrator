//! `spawn_agent`: validate the request, insert a queued run and ask for a slot.

use std::path::PathBuf;

use chrono::Utc;
use serde_json::{Value, json};
use so_accounts::build_launch;
use so_agents::{AgentDef, AgentError, HarnessPref};
use so_core::proto::{
    CAP_EXCEEDED, DEPTH_LIMIT, INVALID_PARAMS, INVALID_REQUEST, NOT_FOUND, RpcError, SpawnParams,
    UNAVAILABLE,
};
use so_core::{
    AccountFile, EventType, Harness, HumanDuration, Isolation, RunState, new_id,
    validate_checkpoints,
};
use so_harness::AnyDriver;
use so_store::{InsertRun, RunRow};

use super::instructions::MAX_DEPTH;
use super::routing::{ChoiceFilter, RoutePins, RoutePlan};
use super::worktree;
use super::{R, RunManager, RunRt, lock, rpc};
use crate::dispatch::{ConnCtx, internal};

struct Validated {
    harness: Harness,
    account: AccountFile,
    prompt: String,
    cwd: PathBuf,
    isolation: Isolation,
    model: Option<String>,
    effort: Option<String>,
    depth: u8,
    timeout_ms: Option<u64>,
    warnings: Vec<String>,
    max_turns: Option<u32>,
    review: bool,
    /// Set when the router chose (some of) the route.
    choice_id: Option<String>,
    route: Option<RoutePlan>,
}

/// The brief of an agent that was spawned without one.
fn default_brief(agent: &AgentDef) -> String {
    format!(
        "Carry out your role as the {} agent: {}",
        agent.name, agent.description
    )
}

/// Applies a model ref in `model` (from the call or `defaults.model`; an agent file's is
/// resolved when it is parsed). A ref pins harness, model and effort. It may not contradict
/// the harness or effort the call named outright, but it replaces the agent's and the
/// defaults' harness and effort (`effort` is the resolved one, used when the ref has none).
/// Returns the ref's harness, if any, with the final model and effort.
fn apply_model_ref(
    explicit_harness: Option<Harness>,
    model: Option<String>,
    explicit_effort: Option<&str>,
    effort: Option<String>,
) -> R<(Option<Harness>, Option<String>, Option<String>)> {
    so_core::resolve_model_ref(explicit_harness, model.as_deref(), explicit_effort)
        .map(|(h, m, e)| (h, m, e.or(effort)))
        .map_err(|e| rpc(INVALID_PARAMS, e))
}

fn agent_error(e: AgentError) -> RpcError {
    match e {
        AgentError::NotFound(n) => rpc(NOT_FOUND, format!("no agent named `{n}`")),
        other => rpc(INVALID_PARAMS, other.to_string()),
    }
}

impl RunManager {
    pub(crate) async fn load_account(&self, name: &str) -> R<AccountFile> {
        let path = self.inner.paths.account_file(name);
        let name = name.to_string();
        self.blocking(move || {
            if !path.exists() {
                return Err(rpc(
                    NOT_FOUND,
                    format!("account not found: `{name}`: run `so account list` for configured accounts, or drop the `account` pin"),
                ));
            }
            AccountFile::load(&path).map_err(|e| rpc(UNAVAILABLE, format!("{e}: {name}")))
        })
        .await?
    }

    pub(crate) fn launch_for(&self, account: &AccountFile) -> R<so_accounts::Launch> {
        let host = self
            .host()
            .ok_or_else(|| rpc(UNAVAILABLE, "the host environment (HOME) is not available"))?;
        build_launch(account, host)
            .map(|launch| launch.with_default_pass_env(&self.config().accounts.pass_env))
            .map_err(|e| {
                rpc(
                    UNAVAILABLE,
                    format!("cannot launch account {}: {e}", account.name),
                )
            })
    }

    /// An account a run can start on now: it exists, is enabled, matches `harness` when one
    /// is given, and its harness can be launched.
    pub(super) async fn usable_account(
        &self,
        name: &str,
        harness: Option<Harness>,
    ) -> R<AccountFile> {
        self.usable_account_matching(name, harness, false).await
    }

    pub(super) async fn usable_account_matching(
        &self,
        name: &str,
        harness: Option<Harness>,
        from_model_ref: bool,
    ) -> R<AccountFile> {
        let account = self.load_account(name).await?;
        if let Some(h) = harness
            && account.harness != h
        {
            let hint = if from_model_ref {
                format!("pin a {} model, or drop the `account` pin", account.harness)
            } else {
                "drop the `harness` pin, or drop the `account` pin".to_string()
            };
            return Err(rpc(
                INVALID_PARAMS,
                format!(
                    "account {} is a {} account, not {h}: {hint} (accounts: `so status`)",
                    account.name, account.harness
                ),
            ));
        }
        if !account.enabled {
            return Err(rpc(
                UNAVAILABLE,
                format!(
                    "account {} is disabled: run `so account enable {}`, or drop the `account` pin",
                    account.name, account.name
                ),
            ));
        }
        AnyDriver::for_harness(account.harness, self.inner.driver_cfg)
            .map_err(|e| rpc(UNAVAILABLE, e.to_string()))?;
        self.launch_for(&account)?;
        Ok(account)
    }

    /// Subagents resolve against their own run, never the orchestrator session directory.
    /// Missing run directory metadata fails closed instead of widening the base.
    pub(super) async fn caller_cwd(
        &self,
        ctx: &ConnCtx,
        session_cwd: Option<String>,
        requested: Option<String>,
    ) -> R<PathBuf> {
        let confined = ctx.run_id.is_some();
        let base = if let Some(id) = &ctx.run_id {
            let id = id.clone();
            let run = self
                .db(move |s| s.get_run(&id))
                .await?
                .ok_or_else(|| rpc(NOT_FOUND, "calling run not found"))?;
            Some(PathBuf::from(run.worktree_path.or(run.cwd).ok_or_else(
                || rpc(INVALID_PARAMS, "calling run has no worktree/cwd"),
            )?))
        } else {
            session_cwd.map(PathBuf::from)
        };
        self.blocking(move || resolve_cwd(base, requested, confined))
            .await?
    }

    async fn validate(&self, ctx: &ConnCtx, p: &SpawnParams) -> R<Validated> {
        so_harness::driver::check_selector(p.model.as_deref(), p.effort.as_deref())
            .map_err(|e| rpc(INVALID_PARAMS, e.to_string()))?;
        let session_id = ctx
            .session_id
            .clone()
            .ok_or_else(|| rpc(INVALID_REQUEST, "hello required"))?;
        let depth = ctx.depth.saturating_add(1);
        if depth > MAX_DEPTH {
            return Err(rpc(
                DEPTH_LIMIT,
                format!(
                    "a run at depth {} cannot spawn: the deepest run is depth {MAX_DEPTH}",
                    ctx.depth
                ),
            ));
        }
        if let Some(checkpoints) = &p.checkpoints {
            validate_checkpoints(checkpoints).map_err(|e| rpc(INVALID_REQUEST, e))?;
        }
        if p.agent.is_none() && p.prompt.as_ref().is_none_or(|s| s.trim().is_empty()) {
            return Err(rpc(INVALID_PARAMS, "prompt is required"));
        }
        if let Some(schema) = &p.output_schema
            && let Err(e) = jsonschema::validator_for(schema)
        {
            return Err(rpc(
                INVALID_PARAMS,
                format!("output_schema is not a valid JSON Schema: {e}"),
            ));
        }
        let timeout_ms = match &p.timeout {
            None => None,
            Some(t) => {
                let d: HumanDuration = t.parse().map_err(|e: so_core::CoreError| {
                    rpc(INVALID_PARAMS, format!("timeout: {e}"))
                })?;
                u64::try_from(d.as_duration().as_millis()).ok()
            }
        };

        let sid = session_id.clone();
        let session = self
            .db(move |s| s.get_session(&sid))
            .await?
            .ok_or_else(|| rpc(NOT_FOUND, format!("session not found: {session_id}")))?;
        let cwd = self.caller_cwd(ctx, session.cwd, p.cwd.clone()).await?;
        let min_free_gb = self.config().disk.min_free_gb;
        if min_free_gb > 0 {
            let data_dir = self.inner.paths.config_dir.clone();
            let spawn_cwd = cwd.clone();
            self.blocking(move || check_disk_space(&[&data_dir, &spawn_cwd], min_free_gb))
                .await??;
        }

        // The agent, if any, supplies defaults the call can override (SPEC 7.2: call
        // argument, then agent file, then config, then the router).
        let agent = match &p.agent {
            None => None,
            Some(name) => {
                let (dir, paths, name) = (cwd.clone(), self.inner.paths.clone(), name.clone());
                let def = self
                    .blocking(move || so_agents::resolve_for_spawn(&dir, &paths, &name))
                    .await?
                    .map_err(agent_error)?;
                Some(def)
            }
        };
        let prompt = match (&p.prompt, &agent) {
            (Some(t), _) if !t.trim().is_empty() => t.clone(),
            (_, Some(a)) => default_brief(a),
            _ => return Err(rpc(INVALID_PARAMS, "prompt is required")),
        };
        let review = p.review || agent.as_ref().is_some_and(|a| a.review);
        validate_checks(review, &p.checks, ctx.run_id.is_some())?;
        let defaults = &self.config().defaults;
        let explicit_harness = match p.harness.as_deref() {
            Some("auto") | None => None,
            Some(h) => Some(
                h.parse::<Harness>()
                    .map_err(|e| rpc(INVALID_PARAMS, e.to_string()))?,
            ),
        };
        let harness_pin = match p.harness.as_deref() {
            Some("auto") => None,
            Some(_) => explicit_harness,
            // An account named by the call decides the harness, over the agent's own.
            None if p.account.is_some() => None,
            None => match agent.as_ref().map(|a| a.harness) {
                Some(HarnessPref::Fixed(h)) => Some(h),
                Some(HarnessPref::Auto) => None,
                None => defaults.harness,
            },
        };
        let model = p
            .model
            .clone()
            .or_else(|| agent.as_ref().and_then(|a| a.model.clone()))
            .or_else(|| defaults.model.clone());
        let effort = p
            .effort
            .clone()
            .or_else(|| agent.as_ref().and_then(|a| a.effort.clone()))
            .or_else(|| defaults.effort.clone());
        let (ref_harness, model, effort) =
            apply_model_ref(explicit_harness, model, p.effort.as_deref(), effort)?;
        let harness_pin = ref_harness.or(harness_pin);
        let allow = agent
            .as_ref()
            .map(|a| a.accounts.clone())
            .unwrap_or_default();
        if let Some(name) = &p.account
            && !allow.is_empty()
            && !allow.contains(name)
        {
            return Err(rpc(
                INVALID_PARAMS,
                format!(
                    "agent `{}` may only run on: {}; pin one of those accounts or drop the `account` pin",
                    p.agent.as_deref().unwrap_or_default(),
                    allow.join(", ")
                ),
            ));
        }

        if let Some(name) = &p.account {
            self.load_account(name).await?;
        }

        // Harness and account both named: nothing to route. Otherwise the router fills in
        // what is open and keeps to what is named.
        let (account, choice_id, route, model, effort) = match (harness_pin, p.account.clone()) {
            (Some(h), Some(name)) => {
                let from_model_ref = ref_harness.is_some() && explicit_harness.is_none();
                let account = self
                    .usable_account_matching(&name, Some(h), from_model_ref)
                    .await?;
                (account, None, None, model, effort)
            }
            (harness, account_pin) => {
                let pins = RoutePins {
                    agent: p.agent.clone(),
                    harness: harness.map(|h| h.as_str().to_string()),
                    account: account_pin,
                    model: model.clone(),
                    effort: effort.clone(),
                    allow_accounts: allow,
                    tool_controls: agent
                        .as_ref()
                        .is_some_and(|a| !a.tools.is_empty() || !a.disallowed_tools.is_empty()),
                };
                let routed = self
                    .route_run(&prompt, &pins, &[], ChoiceFilter::default(), true, None)
                    .await?;
                let mut found = None;
                let mut last = rpc(
                    UNAVAILABLE,
                    "no usable account for the requested route: run `so status` for accounts and headroom, or pin `model` with a ref from `so levels list`",
                );
                for name in &routed.result.ranked_accounts {
                    match self.usable_account(name, Some(routed.result.harness)).await {
                        Ok(a) => {
                            found = Some(a);
                            break;
                        }
                        Err(e) => last = e,
                    }
                }
                let account = found.ok_or(last)?;
                let r = routed.result;
                let plan = RoutePlan {
                    pins,
                    decision: routed.decision,
                };
                (
                    account,
                    Some(r.choice_id),
                    Some(plan),
                    Some(r.model).filter(|m| !m.is_empty()),
                    r.effort,
                )
            }
        };

        if let (Some(m), Some(e)) = (model.as_deref(), effort.as_deref())
            && let Some(problem) = account.harness.model_effort_problem(m, e)
        {
            return Err(rpc(INVALID_PARAMS, problem));
        }

        so_harness::driver::check_launch_values(
            account.harness,
            model.as_deref(),
            effort.as_deref(),
            None,
        )
        .map_err(|e| rpc(INVALID_PARAMS, e.to_string()))?;

        if let Some(a) = &agent {
            // The account selects the actual harness and can override the agent's preference.
            so_agents::materialise::validate_for_spawn(a, &self.inner.paths, Some(account.harness))
                .map_err(agent_error)?;
        }

        let want = p
            .isolation
            .or_else(|| agent.as_ref().and_then(|a| a.isolation))
            .unwrap_or(Isolation::Worktree);
        let probe = cwd.clone();
        let (mut warnings, isolation) = self
            .blocking(move || inspect_isolation(&probe, want))
            .await?;
        // What the agent file asks for and the chosen harness cannot do.
        if let Some(a) = &agent {
            warnings.extend(a.shadow_warnings());
            warnings.extend(
                so_agents::gaps(a, account.harness)
                    .into_iter()
                    .map(|g| format!("agent `{}`: {g}", a.name)),
            );
        }
        Ok(Validated {
            harness: account.harness,
            account,
            prompt,
            cwd,
            isolation,
            model,
            effort,
            depth,
            timeout_ms,
            warnings,
            max_turns: p
                .max_turns
                .or_else(|| agent.as_ref().and_then(|a| a.max_turns)),
            review,
            choice_id,
            route,
        })
    }

    /// Creates a queued run and starts it when a slot is free. Returns the run id and the
    /// warnings for the caller.
    pub async fn spawn(&self, ctx: &ConnCtx, p: SpawnParams) -> R<(String, Vec<String>)> {
        self.spawn_with_id(ctx, p, new_id()).await
    }

    /// [`RunManager::spawn`] with the run id chosen by the caller, so it can arrange to
    /// cancel the run before the spawn has finished.
    pub async fn spawn_with_id(
        &self,
        ctx: &ConnCtx,
        p: SpawnParams,
        run_id: String,
    ) -> R<(String, Vec<String>)> {
        let v = self.validate(ctx, &p).await?;
        let mut prompt = v.prompt;
        let checkpoints_json = if let Some(checkpoints) = &p.checkpoints {
            prompt.push_str("\n\n## Definition of done\n");
            for checkpoint in checkpoints {
                prompt.push_str("\n- ");
                prompt.push_str(&checkpoint.id);
                prompt.push_str(": ");
                prompt.push_str(&checkpoint.text);
            }
            Some(serde_json::to_string(checkpoints).map_err(internal)?)
        } else {
            None
        };
        let warnings = v.warnings.clone();
        let row = RunRow {
            id: run_id.clone(),
            session_id: ctx.session_id.clone().unwrap_or_default(),
            parent_run_id: ctx.run_id.clone(),
            depth: i64::from(v.depth),
            name: p.name.clone(),
            agent: p.agent.clone(),
            choice_id: v.choice_id,
            harness: v.harness,
            account: Some(v.account.name.clone()),
            model: v.model,
            effort: v.effort,
            cwd: Some(v.cwd.to_string_lossy().into_owned()),
            worktree_path: None,
            branch: None,
            native_session_id: None,
            state: RunState::Queued,
            review: v.review,
            output_schema: p.output_schema.as_ref().map(Value::to_string),
            result_json: None,
            checkpoints_json,
            report_json: None,
            error_kind: None,
            prompt: Some(prompt),
            created_at: Utc::now(),
            started_at: None,
            finished_at: None,
            isolation: v.isolation,
            max_turns: v.max_turns,
            worktree_base: None,
            worktree_repo: None,
            timeout_ms: v.timeout_ms,
        };
        // Detached: a client that disconnects mid-call must not leave a queued run that
        // nothing will ever start.
        let mgr = self.clone();
        let checks = p.checks.clone();
        let check_attempts = p.check_attempts;
        let prose_result = p.prose_result;
        let route = v.route;
        tokio::spawn(async move {
            mgr.enqueue(row, checks, check_attempts, prose_result, None, route)
                .await
        })
        .await
        .map_err(internal)??;
        Ok((run_id, warnings))
    }

    /// Inserts the run and asks for a slot. `checks` and `fork_from` are written before the
    /// run exists, so the queue never starts it without them.
    pub(super) async fn enqueue(
        &self,
        row: RunRow,
        checks: Vec<String>,
        check_attempts: Option<u32>,
        prose_result: bool,
        fork_from: Option<String>,
        route: Option<RoutePlan>,
    ) -> R<()> {
        let id = row.id.clone();
        self.issue_run_token(&id).await?;
        let (pins, decision) = match route {
            Some(r) => (
                Some(serde_json::to_string(&r.pins).map_err(internal)?),
                Some(r.decision),
            ),
            None => (None, None),
        };
        let turn_prompt = row.prompt.clone();
        {
            let (rid, fork) = (id.clone(), fork_from);
            self.db(move |s| {
                if let Some(p) = &turn_prompt {
                    s.set_run_turn_prompt(&rid, p)?;
                }
                if !checks.is_empty() {
                    s.set_run_checks(&rid, &checks)?;
                }
                if let Some(attempts) = check_attempts {
                    s.set_run_check_attempts(&rid, attempts)?;
                }
                if prose_result {
                    s.set_run_prose_result(&rid, true)?;
                }
                if let Some(p) = &pins {
                    s.set_run_route(&rid, p)?;
                }
                match &fork {
                    Some(n) => s.set_run_fork(&rid, n),
                    None => Ok(()),
                }
            })
            .await?;
        }
        let session = row.session_id.clone();
        let data = json!({
            "harness": row.harness,
            "account": row.account,
            "name": row.name,
            "depth": row.depth,
            "parent_run": row.parent_run_id,
        });
        lock(&self.inner.runs).insert(id.clone(), RunRt::default());
        let max = self.config().limits.max_children as usize;
        let inserted = self.db(move |s| s.insert_run_checked(&row, max)).await;
        match inserted {
            Ok(InsertRun::Inserted) => {}
            Ok(InsertRun::ChildCap { active }) => {
                lock(&self.inner.runs).remove(&id);
                return Err(rpc(
                    CAP_EXCEEDED,
                    format!(
                        "this run already has {active} active children (limits.max_children = {max})"
                    ),
                ));
            }
            Err(e) => {
                lock(&self.inner.runs).remove(&id);
                return Err(e);
            }
        }
        self.emit(&session, Some(&id), EventType::RunQueued, data)
            .await;
        if let Some(decision) = decision {
            self.emit(&session, Some(&id), EventType::RouteDecision, decision)
                .await;
        }
        self.drain_once().await;
        Ok(())
    }
}

/// `checks` are `ci`, `pr_threads` or `cmd:<shell command>`, and only make sense with
/// `review: true`.
fn validate_checks(review: bool, checks: &[String], subagent: bool) -> R<()> {
    if !checks.is_empty() && !review {
        return Err(rpc(INVALID_PARAMS, "checks need review: true"));
    }
    for c in checks {
        if subagent && c != "ci" && c != "pr_threads" {
            return Err(rpc(
                INVALID_PARAMS,
                "subagent callers may use only ci and pr_threads checks; cmd: requires a depth-0 caller",
            ));
        }
        let ok = c == "ci"
            || c == "pr_threads"
            || c.strip_prefix("cmd:")
                .is_some_and(|cmd| !cmd.trim().is_empty());
        if !ok {
            return Err(rpc(
                INVALID_PARAMS,
                format!("unknown check `{c}`: use ci, pr_threads or cmd:<command>"),
            ));
        }
    }
    Ok(())
}

/// Resolve a requested directory and, for subagents, confine it to the calling run base.
fn resolve_cwd(base: Option<PathBuf>, requested: Option<String>, confined: bool) -> R<PathBuf> {
    let base = base
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("/"));
    let cwd = match requested {
        Some(c) => base.join(c),
        None => base.clone(),
    };
    let cwd = cwd.canonicalize().map_err(|e| {
        rpc(
            INVALID_PARAMS,
            format!("cwd {} is not usable: {e}", cwd.display()),
        )
    })?;
    if confined {
        let base = base.canonicalize().map_err(|e| {
            rpc(
                INVALID_PARAMS,
                format!("calling run base cwd is not usable: {e}"),
            )
        })?;
        if !cwd.starts_with(&base) {
            return Err(rpc(
                INVALID_PARAMS,
                format!(
                    "subagent cwd must resolve inside calling run base {}",
                    base.display()
                ),
            ));
        }
    }
    if !cwd.is_dir() {
        return Err(rpc(
            INVALID_PARAMS,
            format!("cwd {} is not a directory", cwd.display()),
        ));
    }
    Ok(cwd)
}

/// Decides whether worktree isolation is possible in `cwd`.
fn inspect_isolation(cwd: &std::path::Path, want: Isolation) -> (Vec<String>, Isolation) {
    let mut warnings = Vec::new();
    let mut isolation = want;
    if want == Isolation::Worktree {
        match worktree::repo_info(cwd) {
            Some(i) if i.has_head => {
                if i.dirty {
                    warnings.push(format!(
                        "{} has uncommitted changes; they are not carried over to the worktree",
                        i.toplevel.display()
                    ));
                }
            }
            Some(i) => {
                warnings.push(format!(
                    "{} has no commits; running without worktree isolation",
                    i.toplevel.display()
                ));
                isolation = Isolation::None;
            }
            None => {
                warnings.push(format!(
                    "{} is not a git repository; running without worktree isolation",
                    cwd.display()
                ));
                isolation = Isolation::None;
            }
        }
    }
    (warnings, isolation)
}

fn check_disk_space(paths: &[&std::path::Path], min_free_gb: u64) -> R<()> {
    let min_bytes = crate::disk::gib_to_bytes(min_free_gb);
    for path in paths {
        let Ok(free) = crate::disk::free_bytes(path) else {
            continue;
        };
        if u128::from(free) < min_bytes {
            return Err(rpc(
                UNAVAILABLE,
                format!(
                    "not enough disk space: {} GiB free on {} (disk.min_free_gb = {min_free_gb}); free space or lower disk.min_free_gb",
                    crate::disk::format_gib(free),
                    path.display(),
                ),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use so_core::proto::SpawnParams;
    use so_core::{Config, Paths};
    use so_store::{SessionRow, Store};

    use super::*;
    use crate::dispatch::ConnCtx;

    #[tokio::test]
    async fn spawn_refuses_when_free_space_below_min_free_gb() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::from_dir(dir.path().to_path_buf());
        so_core::AccountFile::new("claude-t", Harness::Claude, "~/.claude-t", "claude")
            .unwrap()
            .save(&paths)
            .unwrap();
        let mut cfg = Config::default();
        cfg.disk.min_free_gb = 1_000_000_000;
        let m = RunManager::new(
            Store::open_in_memory().unwrap(),
            cfg,
            paths,
            None,
            dir.path().join("s.sock"),
            None,
            Default::default(),
        );
        let session = SessionRow {
            id: new_id(),
            kind: so_core::SessionKind::Orchestrator,
            client: "t".into(),
            cwd: Some(dir.path().to_string_lossy().into_owned()),
            account: None,
            pid: None,
            started_at: Utc::now(),
            ended_at: None,
            status: "active".into(),
        };
        m.store().insert_session(&session).unwrap();
        let ctx = ConnCtx::acting_in(&session.id);
        let p = SpawnParams {
            prompt: Some("hello".into()),
            account: Some("claude-t".into()),
            harness: Some("claude".into()),
            isolation: Some(Isolation::None),
            ..Default::default()
        };
        let err = m.spawn(&ctx, p).await.unwrap_err();
        assert!(
            err.message.contains("not enough disk space"),
            "{}",
            err.message
        );
        assert!(
            err.message.contains("disk.min_free_gb = 1000000000"),
            "{}",
            err.message
        );
    }

    #[tokio::test]
    async fn spawn_allows_when_min_free_gb_is_zero() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::from_dir(dir.path().to_path_buf());
        so_core::AccountFile::new("claude-t", Harness::Claude, "~/.claude-t", "claude")
            .unwrap()
            .save(&paths)
            .unwrap();
        let mut cfg = Config::default();
        cfg.disk.min_free_gb = 0;
        let m = RunManager::new(
            Store::open_in_memory().unwrap(),
            cfg,
            paths,
            None,
            dir.path().join("s.sock"),
            None,
            Default::default(),
        );
        let session = SessionRow {
            id: new_id(),
            kind: so_core::SessionKind::Orchestrator,
            client: "t".into(),
            cwd: Some(dir.path().to_string_lossy().into_owned()),
            account: None,
            pid: None,
            started_at: Utc::now(),
            ended_at: None,
            status: "active".into(),
        };
        m.store().insert_session(&session).unwrap();
        let ctx = ConnCtx::acting_in(&session.id);
        let p = SpawnParams {
            prompt: Some("hello".into()),
            account: Some("claude-t".into()),
            harness: Some("claude".into()),
            isolation: Some(Isolation::None),
            ..Default::default()
        };
        // Fails later on missing HostEnv, not on disk space.
        let err = m.spawn(&ctx, p).await.unwrap_err();
        assert!(
            !err.message.contains("not enough disk space"),
            "{}",
            err.message
        );
    }
}
