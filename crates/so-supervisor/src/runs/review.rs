//! The review gate (SPEC 7.5): checks when a `review: true` run finishes, then
//! `accept_run` / `reject_run`.
//!
//! `cmd:` checks run a shell command chosen by the orchestrator (the `checks` of its
//! `spawn_agent` call; never task text or the run's output) with `sh -c` in the run's
//! directory, under a 10 minute limit. They run with the daemon's privileges, outside the
//! harness sandbox.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use so_core::proto::{AcceptParams, AcceptResult, AckResult, INVALID_REQUEST, RejectParams};
use so_core::{EventType, MessageKind, RunState};
use so_harness::RunControl;
use so_store::{RunPatch, RunRow};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use super::ci_summary;
use super::clairic;
use super::lifecycle::{Outcome, excerpt};
use super::resume::Resumed;
use super::worktree;
use super::{LockKind, R, RunManager, SHUTDOWN_DEADLINE, lock, rpc};
use crate::dispatch::ConnCtx;

/// Longest a single check may run.
pub(crate) const CHECK_TIMEOUT: Duration = Duration::from_secs(600);
const OUTPUT_TAIL: usize = 600;
const GH_TIMEOUT: Duration = Duration::from_secs(60);

/// The result of one check.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CheckOutcome {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

impl CheckOutcome {
    fn pass(name: &str) -> Self {
        Self {
            name: name.into(),
            ok: true,
            detail: String::new(),
        }
    }

    fn fail(name: &str, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ok: false,
            detail: detail.into(),
        }
    }
}

/// Everything captured from a finished child process.
struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Most output kept per stream; the rest is read and dropped so the child never blocks.
const OUTPUT_CAP: usize = 64 * 1024;
/// How long output may keep arriving after the child itself has exited.
const PIPE_GRACE: Duration = Duration::from_millis(250);

/// Kills the child's whole process group when dropped: on a time limit and on a cancelled
/// check. After a clean exit it is disarmed when both pipes closed, so a background process
/// that detached itself (output redirected away) is left running; one that still holds
/// the pipes is killed.
struct GroupGuard(Option<u32>);

impl GroupGuard {
    fn kill(&self) {
        let pid = self.0.and_then(|p| i32::try_from(p).ok());
        if let Some(pid) = pid.and_then(rustix::process::Pid::from_raw) {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
    }
}

impl Drop for GroupGuard {
    fn drop(&mut self) {
        self.kill();
    }
}

async fn read_capped<R: tokio::io::AsyncRead + Unpin>(
    mut r: R,
    buf: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
) {
    let mut chunk = [0u8; 8192];
    loop {
        match r.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                let mut b = buf.lock().unwrap_or_else(|e| e.into_inner());
                let room = OUTPUT_CAP.saturating_sub(b.len());
                b.extend_from_slice(&chunk[..n.min(room)]);
            }
        }
    }
}

/// Runs `cmd` in its own process group and waits for it, at most `limit`. Output is
/// capped. A background process that holds the pipes open does not delay the result: the
/// readers get a short grace after the child exits, then the group is killed. Dropping
/// the future kills the group too.
async fn run_capture(mut cmd: Command, limit: Duration) -> Result<Ran, String> {
    use std::sync::{Arc, Mutex};
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| format!("could not start: {e}"))?;
    let guard = GroupGuard(child.id());
    let out = child.stdout.take().ok_or("no stdout")?;
    let err = child.stderr.take().ok_or("no stderr")?;
    let (out_buf, err_buf) = (
        Arc::new(Mutex::new(Vec::new())),
        Arc::new(Mutex::new(Vec::new())),
    );
    let mut out_task = tokio::spawn(read_capped(out, out_buf.clone()));
    let mut err_task = tokio::spawn(read_capped(err, err_buf.clone()));
    let status = match tokio::time::timeout(limit, child.wait()).await {
        Ok(status) => status.map_err(|e| e.to_string()),
        Err(_) => {
            guard.kill();
            let _ = child.wait().await;
            out_task.abort();
            err_task.abort();
            return Err(format!("timed out after {}s", limit.as_secs()));
        }
    };
    let _ = tokio::time::timeout(PIPE_GRACE, async {
        let _ = (&mut out_task).await;
        let _ = (&mut err_task).await;
    })
    .await;
    // Both pipes closed: nothing is left holding them, so there is no group to clean up.
    let pipes_closed = out_task.is_finished() && err_task.is_finished();
    out_task.abort();
    err_task.abort();
    let mut guard = guard;
    if pipes_closed {
        guard.0 = None;
    }
    drop(guard);
    let text = |b: &Mutex<Vec<u8>>| {
        String::from_utf8_lossy(&b.lock().unwrap_or_else(|e| e.into_inner())).into_owned()
    };
    Ok(Ran {
        code: status?.code(),
        stdout: text(&out_buf),
        stderr: text(&err_buf),
    })
}

fn tail(text: &str) -> String {
    let t = text.trim();
    let n = t.chars().count();
    if n <= OUTPUT_TAIL {
        return t.to_string();
    }
    let s: String = t.chars().skip(n - OUTPUT_TAIL).collect();
    format!("…{s}")
}

async fn check_cmd(name: &str, cmd: &str, cwd: &Path, limit: Duration) -> CheckOutcome {
    let mut c = Command::new("sh");
    c.arg("-c").arg(cmd).current_dir(cwd);
    match run_capture(c, limit).await {
        Ok(r) if r.code == Some(0) => CheckOutcome::pass(name),
        Ok(r) => {
            let both = format!("{}\n{}", r.stdout, r.stderr);
            CheckOutcome::fail(
                name,
                format!(
                    "exited with {}: {}",
                    r.code.map_or("a signal".to_string(), |c| c.to_string()),
                    tail(&both)
                ),
            )
        }
        Err(e) => CheckOutcome::fail(name, e),
    }
}

async fn gh(program: &Path, args: &[&str], cwd: &Path) -> Result<Ran, String> {
    let mut c = Command::new(program);
    c.args(args).current_dir(cwd);
    run_capture(c, GH_TIMEOUT)
        .await
        .map_err(|e| format!("gh {e}"))
}

/// The pull request number of `branch`.
async fn pr_number(program: &Path, branch: &str, cwd: &Path) -> Result<u64, String> {
    let r = gh(program, &["pr", "view", branch, "--json", "number"], cwd).await?;
    if r.code != Some(0) {
        return Err(format!(
            "no pull request for branch {branch}: {}",
            tail(&r.stderr)
        ));
    }
    parse_pr_number(&r.stdout)
}

/// Extracts the GitHub Actions job id from `.../actions/runs/<run>/job/<job>`.
pub(crate) fn parse_actions_job_id(link: &str) -> Option<&str> {
    let path = link.split(['?', '#']).next()?.trim_end_matches('/');
    let (_, after_runs) = path.split_once("/actions/runs/")?;
    let (run_id, rest) = after_runs.split_once("/job/")?;
    if run_id.is_empty() || !run_id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let job_id = rest.split('/').next().unwrap_or("");
    if job_id.is_empty() || !job_id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(job_id)
}

pub(crate) fn parse_pr_number(json: &str) -> Result<u64, String> {
    serde_json::from_str::<Value>(json)
        .ok()
        .and_then(|v| v["number"].as_u64())
        .ok_or_else(|| "gh pr view returned no pull request number".to_string())
}

/// `gh pr checks --json state`: green when every check is SUCCESS, SKIPPED or NEUTRAL.
/// An empty list is not green: nothing has reported yet.
pub(crate) fn ci_verdict(json: &str) -> Result<(), String> {
    let v: Value = serde_json::from_str(json).map_err(|_| "gh pr checks gave no JSON")?;
    let checks = v.as_array().ok_or("gh pr checks gave no list")?;
    if checks.is_empty() {
        return Err("the pull request has no checks yet".into());
    }
    let bad: Vec<String> = checks
        .iter()
        .filter(|c| !matches!(c["state"].as_str(), Some("SUCCESS" | "SKIPPED" | "NEUTRAL")))
        .map(|c| {
            format!(
                "{} ({})",
                c["name"].as_str().unwrap_or("?"),
                c["state"].as_str().unwrap_or("?")
            )
        })
        .collect();
    if bad.is_empty() {
        Ok(())
    } else {
        Err(format!("checks not green: {}", bad.join(", ")))
    }
}

/// The GraphQL answer for review threads: no unresolved thread and no outstanding
/// `CHANGES_REQUESTED`.
pub(crate) fn threads_verdict(json: &str) -> Result<(), String> {
    let v: Value = serde_json::from_str(json).map_err(|_| "gh api gave no JSON")?;
    let pr = &v["data"]["repository"]["pullRequest"];
    if pr.is_null() {
        return Err("gh api returned no pull request".into());
    }
    if pr["reviewThreads"]["pageInfo"]["hasNextPage"] == json!(true) {
        return Err("more than 100 review threads; cannot verify them all".into());
    }
    let unresolved = pr["reviewThreads"]["nodes"].as_array().map_or(0, |n| {
        n.iter().filter(|t| t["isResolved"] != json!(true)).count()
    });
    let mut problems = Vec::new();
    if unresolved > 0 {
        problems.push(format!("{unresolved} unresolved review thread(s)"));
    }
    if pr["reviewDecision"].as_str() == Some("CHANGES_REQUESTED") {
        problems.push("changes requested".to_string());
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join(", "))
    }
}

fn is_check_green(c: &Value) -> bool {
    match c["bucket"].as_str() {
        Some("pass" | "skipping") => true,
        Some(_) => false,
        None => matches!(c["state"].as_str(), Some("SUCCESS" | "SKIPPED" | "NEUTRAL")),
    }
}

fn is_check_failed(c: &Value) -> bool {
    match c["bucket"].as_str() {
        Some("fail" | "cancel") => true,
        Some(_) => false,
        None => !matches!(
            c["state"].as_str(),
            Some("SUCCESS" | "SKIPPED" | "NEUTRAL" | "PENDING" | "QUEUED" | "IN_PROGRESS")
        ),
    }
}

fn merge_clairic(summary: &mut ci_summary::FailureSummary, ans: clairic::ClairicAnswer) {
    if summary.first_error.is_none() {
        summary.first_error = ans.first_error;
    }
    if summary.step.is_empty()
        && let Some(step) = ans.step
    {
        summary.step = step;
    }
    if summary.locations.is_empty()
        && let Some(loc) = ans.location
    {
        summary.locations.push(loc);
    }
    if summary.failing_tests.is_empty() {
        summary.failing_tests = ans.failing_tests;
    }
}

async fn summarize_failed_check(
    gh_program: &Path,
    review_cfg: &so_core::config::Review,
    check: &Value,
    cwd: &Path,
) -> String {
    let name = check["name"].as_str().unwrap_or("?");
    let state = check["state"].as_str().unwrap_or("?");
    let link = check["link"].as_str().unwrap_or("");
    let workflow = check["workflow"].as_str().filter(|s| !s.is_empty());

    if let Some(job_id) = parse_actions_job_id(link)
        && let Ok(r) = gh(
            gh_program,
            &["run", "view", "--job", job_id, "--log-failed"],
            cwd,
        )
        .await
        && r.code == Some(0)
        && !r.stdout.trim().is_empty()
    {
        let mut summary = ci_summary::extract(&r.stdout, workflow);
        if !summary.is_confident() {
            let cleaned = ci_summary::clean_log(&r.stdout);
            if let Some(ans) = clairic::extract(&review_cfg.clairic, &cleaned).await {
                merge_clairic(&mut summary, ans);
            }
        }
        if summary.is_confident() {
            return summary.render(review_cfg.summary_cap);
        }
        let log_tail = ci_summary::tail_summary(&r.stdout, review_cfg.summary_cap);
        if !log_tail.is_empty() {
            return log_tail;
        }
    }

    if link.is_empty() {
        format!("{name} ({state})")
    } else {
        format!("{name} ({state}) {link}")
    }
}

async fn check_ci(
    gh_program: &Path,
    review_cfg: &so_core::config::Review,
    poll_interval: Duration,
    branch: Option<&str>,
    cwd: &Path,
) -> CheckOutcome {
    let Some(branch) = branch else {
        return CheckOutcome::fail("ci", "the run has no branch, so no pull request");
    };
    let number = match pr_number(gh_program, branch, cwd).await {
        Ok(n) => n,
        Err(e) => return CheckOutcome::fail("ci", e),
    };
    let num_str = number.to_string();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(review_cfg.ci_wait_secs);

    let (raw_json, checks) = loop {
        // `gh pr checks` exits non-zero while checks are pending or failing but still prints.
        let r = match gh(
            gh_program,
            &[
                "pr",
                "checks",
                &num_str,
                "--json",
                "name,state,bucket,link,workflow",
            ],
            cwd,
        )
        .await
        {
            Ok(r) => r,
            Err(e) => return CheckOutcome::fail("ci", e),
        };
        let parsed: Vec<Value> = match serde_json::from_str::<Value>(&r.stdout)
            .ok()
            .and_then(|v| v.as_array().cloned())
        {
            Some(arr) => arr,
            None => {
                let msg = if r.code != Some(0) && !r.stderr.trim().is_empty() {
                    tail(&r.stderr)
                } else {
                    "gh pr checks gave no JSON".into()
                };
                return CheckOutcome::fail("ci", msg);
            }
        };
        let waiting = parsed.is_empty()
            || parsed
                .iter()
                .any(|c| c["bucket"].as_str() == Some("pending"));
        if waiting {
            let now = tokio::time::Instant::now();
            if now < deadline {
                tokio::time::sleep(poll_interval.min(deadline - now)).await;
                continue;
            }
        }
        break (r.stdout, parsed);
    };

    if checks.is_empty() {
        return CheckOutcome::fail("ci", "the pull request has no checks yet");
    }
    if checks.iter().all(is_check_green) {
        return CheckOutcome::pass("ci");
    }

    let failed: Vec<&Value> = checks.iter().filter(|c| is_check_failed(c)).collect();
    if failed.is_empty() {
        return match ci_verdict(&raw_json) {
            Ok(()) => CheckOutcome::pass("ci"),
            Err(e) => {
                CheckOutcome::fail("ci", ci_summary::truncate_chars(&e, review_cfg.summary_cap))
            }
        };
    }

    let mut summaries = Vec::new();
    for c in failed.into_iter().take(3) {
        summaries.push(summarize_failed_check(gh_program, review_cfg, c, cwd).await);
    }
    let detail = ci_summary::truncate_chars(&summaries.join("; "), review_cfg.summary_cap);
    CheckOutcome::fail("ci", detail)
}

async fn check_threads(gh_program: &Path, branch: Option<&str>, cwd: &Path) -> CheckOutcome {
    let Some(branch) = branch else {
        return CheckOutcome::fail("pr_threads", "the run has no branch, so no pull request");
    };
    let number = match pr_number(gh_program, branch, cwd).await {
        Ok(n) => n,
        Err(e) => return CheckOutcome::fail("pr_threads", e),
    };
    let number = number.to_string();
    let args = [
        "api",
        "graphql",
        "-F",
        "owner={owner}",
        "-F",
        "name={repo}",
        "-F",
        &format!("number={number}"),
        "-f",
        &format!("query={}", ci_summary::THREADS_QUERY_DETAILED),
    ];
    match gh(gh_program, &args, cwd).await {
        Ok(r) if r.code == Some(0) => match threads_verdict(&r.stdout) {
            Ok(()) => CheckOutcome::pass("pr_threads"),
            Err(verdict) => {
                let detail = match ci_summary::threads_summary(&r.stdout) {
                    Ok(s) if !s.is_empty() => s,
                    _ => verdict,
                };
                CheckOutcome::fail("pr_threads", detail)
            }
        },
        Ok(r) => CheckOutcome::fail("pr_threads", tail(&r.stderr)),
        Err(e) => CheckOutcome::fail("pr_threads", e),
    }
}

/// Runs the checks in order, all of them.
pub(crate) async fn run_checks(
    checks: &[String],
    cwd: &Path,
    branch: Option<&str>,
    gh_program: &Path,
    review_cfg: &so_core::config::Review,
    poll_interval: Duration,
) -> Vec<CheckOutcome> {
    let mut out = Vec::new();
    for c in checks {
        out.push(match c.as_str() {
            "ci" => check_ci(gh_program, review_cfg, poll_interval, branch, cwd).await,
            "pr_threads" => check_threads(gh_program, branch, cwd).await,
            other => match other.strip_prefix("cmd:") {
                Some(cmd) => check_cmd(other, cmd, cwd, CHECK_TIMEOUT).await,
                None => CheckOutcome::fail(other, "unknown check"),
            },
        });
    }
    out
}

/// What the pump should do after a run's final result.
pub(crate) enum Gate {
    /// The run went to `pending_review`; the pump is finished.
    Entered,
    /// The failed checks were sent to the child; keep going and check again on its next
    /// finished turn.
    Retry,
}

impl RunManager {
    /// Review gate for a `review: true` run that produced `result_json`. `failures` is how
    /// many times its checks already failed.
    pub(crate) async fn review_gate(
        &self,
        run_id: &str,
        control: &RunControl,
        result_json: Option<String>,
        failures: u32,
    ) -> Gate {
        let id = run_id.to_string();
        let loaded = self
            .db(move |s| {
                Ok((
                    s.get_run(&id)?,
                    s.get_run_checks(&id)?,
                    s.get_run_check_attempts(&id)?,
                ))
            })
            .await;
        let Ok((Some(row), checks, per_run_attempts)) = loaded else {
            return self
                .enter_review(run_id, control, result_json, &[], 0)
                .await;
        };
        let attempts = per_run_attempts.unwrap_or_else(|| self.config().review.check_attempts);
        let cwd = row
            .worktree_path
            .as_ref()
            .or(row.cwd.as_ref())
            .map(std::path::PathBuf::from);
        let gh_program = self.gh_program();
        let review_cfg = self.config().review.clone();
        let poll_interval = self.ci_poll_interval();
        let outcomes = match cwd {
            Some(cwd) => {
                // A cancel stops the checks (dropping them kills their processes).
                tokio::select! {
                    o = run_checks(&checks, &cwd, row.branch.as_deref(), &gh_program, &review_cfg, poll_interval) => o,
                    () = self.cancelled(run_id) => return Gate::Entered,
                }
            }
            None => checks
                .iter()
                .map(|c| CheckOutcome::fail(c, "the run has no working directory to check"))
                .collect(),
        };
        for o in &outcomes {
            self.emit(
                &row.session_id,
                Some(run_id),
                EventType::CheckResult,
                json!({"name": o.name, "ok": o.ok, "detail": excerpt(&o.detail, 300)}),
            )
            .await;
        }
        let failed: Vec<CheckOutcome> = outcomes.into_iter().filter(|o| !o.ok).collect();
        if failed.is_empty() {
            return self
                .enter_review(run_id, control, result_json, &[], attempts)
                .await;
        }
        if failures < attempts {
            let n = failures + 1;
            let mut text = format!(
                "Your work did not pass its review checks (attempt {n} of {attempts}). Fix the problems, commit and push, then finish again.\n"
            );
            for f in &failed {
                text.push_str(&format!("- {}: {}\n", f.name, f.detail));
            }
            if control.send(&text).await.is_ok() {
                let (id, t) = (run_id.to_string(), text.clone());
                let _ = self.db(move |s| s.set_run_turn_prompt(&id, &t)).await;
                let _ = self
                    .store_message(
                        &row.session_id,
                        row.parent_run_id.as_deref(),
                        Some(run_id),
                        MessageKind::Message,
                        &text,
                        true,
                    )
                    .await;
                return Gate::Retry;
            }
        }
        self.enter_review(run_id, control, result_json, &failed, attempts)
            .await
    }

    /// Resolves once a cancel of the run was requested.
    async fn cancelled(&self, run_id: &str) {
        while !self.is_cancelling(run_id) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// `running -> pending_review`. The harness process is stopped; its native session
    /// stays for `reject_run` to resume. The parent gets a `result` message.
    async fn enter_review(
        &self,
        run_id: &str,
        control: &RunControl,
        result_json: Option<String>,
        failed: &[CheckOutcome],
        attempts: u32,
    ) -> Gate {
        // Take the process out of service first, while the run is still `running`. With no
        // live handle a message that arrives now stays unread and is handed to the next
        // process; once the state reads `pending_review` a reject may resume the run, and
        // a teardown still in flight would clear the new process's handle and attempt.
        if let Some(rt) = lock(&self.inner.runs).get_mut(run_id) {
            rt.live = None;
        }
        let _ = control.shutdown(SHUTDOWN_DEADLINE).await;
        let attempt = {
            let id = run_id.to_string();
            self.db(move |s| {
                let open = s
                    .list_attempts(&id, 1000)?
                    .into_iter()
                    .rev()
                    .find(|a| a.ended_at.is_none());
                if let Some(a) = &open {
                    s.finish_attempt(&a.id, "pending_review", chrono::Utc::now())?;
                }
                Ok(open.map(|a| a.id))
            })
            .await
            .ok()
            .flatten()
        };
        // From the state change to the message nothing may resume the run: a reject
        // waits on this lock, so its events come after these.
        let _gate = self.lock_run(LockKind::Gate, run_id).await;
        let id = run_id.to_string();
        let row = match self.db(move |s| s.get_run(&id)).await {
            Ok(Some(row)) => row,
            other => {
                // Without the row there is nothing to announce the gate with.
                let why = match other {
                    Err(e) => e.message,
                    _ => "the run is gone".to_string(),
                };
                tracing::error!(%run_id, %why, "cannot read the run at the review gate");
                self.relabel_attempt(attempt, "failed").await;
                let reason = format!("could not read the run at the review gate: {why}");
                self.fail_run(run_id, so_core::ErrorKind::Other, &reason)
                    .await;
                return Gate::Entered;
            }
        };
        let reason: Option<String> = if failed.is_empty() {
            None
        } else {
            Some(
                failed
                    .iter()
                    .map(|f| format!("{}: {}", f.name, f.detail))
                    .collect::<Vec<_>>()
                    .join("; "),
            )
        };
        let gate_report = reason
            .as_ref()
            .map(|r| so_core::RunReport::blocked(vec![r.clone()], so_core::ReportSource::Gate));
        if let Some(report) = &gate_report {
            if let Ok(report_json) = serde_json::to_string(report) {
                let id = run_id.to_string();
                if let Err(e) = self.db(move |s| s.set_run_report(&id, &report_json)).await {
                    tracing::warn!(%run_id, error = %e.message, "could not store gate report");
                }
            }
        } else {
            self.build_and_store_report(run_id, result_json.as_deref(), None)
                .await;
        }
        let id = run_id.to_string();
        let moved = self
            .db_raw(move |s| s.update_run_state(&id, RunState::Running, RunState::PendingReview))
            .await;
        match moved {
            Ok(()) => {}
            Err(
                so_store::StoreError::StateConflict { .. }
                | so_store::StoreError::InvalidTransition { .. },
            ) => {
                // Someone moved the run first: a cancel, or a failure. Label the attempt
                // with what the run is now.
                let id = run_id.to_string();
                let now = self.db(move |s| s.get_run(&id)).await.ok().flatten();
                let label = now.map_or("lost", |r| r.state.as_str());
                self.relabel_attempt(attempt, label).await;
                return Gate::Entered;
            }
            Err(e) => {
                self.relabel_attempt(attempt, "failed").await;
                let reason = format!("could not record the review state: {e}");
                self.fail_run(run_id, so_core::ErrorKind::Other, &reason)
                    .await;
                return Gate::Entered;
            }
        }
        let delay = self.gate_delay();
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        // The state is committed: whatever else goes wrong, the run is at the gate and
        // must be announced.
        let id = run_id.to_string();
        let patch = RunPatch {
            result_json: Some(result_json),
            ..RunPatch::default()
        };
        let faulty = self
            .inner
            .fault_gate_result
            .load(std::sync::atomic::Ordering::SeqCst);
        let stored = if faulty {
            Err(rpc(so_core::proto::INTERNAL_ERROR, "injected store fault"))
        } else {
            self.db(move |s| s.patch_run(&id, &patch)).await
        };
        if let Err(e) = stored {
            tracing::error!(%run_id, error = %e.message, "could not store the result at the review gate");
        }
        let names: Vec<&str> = failed.iter().map(|f| f.name.as_str()).collect();
        let mut ev = json!({
            "from": RunState::Running,
            "to": RunState::PendingReview,
            "failed_checks": names,
        });
        if let Some(report) = &gate_report
            && let Ok(v) = serde_json::to_value(report)
        {
            ev["blocked"] = v;
        }
        self.emit(&row.session_id, Some(run_id), EventType::StateChanged, ev)
            .await;
        self.inner.finished.send_modify(|n| *n += 1);
        // A pending review holds no slot: let the queue use it.
        self.request_drain();
        let body = if reason.is_some() {
            let mut b = format!("Run {run_id} is ready for review, but checks failed:\n");
            for f in failed {
                b.push_str(&format!("- {}: {}\n", f.name, f.detail));
            }
            b.push_str(&format!("Blocked after {attempts} attempt(s).\n"));
            b
        } else {
            format!("Run {run_id} is ready for review.")
        };
        let _ = self
            .store_message(
                &row.session_id,
                Some(run_id),
                row.parent_run_id.as_deref(),
                MessageKind::Result,
                &body,
                false,
            )
            .await;
        Gate::Entered
    }

    /// Changes the outcome recorded on an attempt that `enter_review` already closed.
    async fn relabel_attempt(&self, attempt: Option<String>, outcome: &str) {
        if let Some(aid) = attempt {
            let outcome = outcome.to_string();
            let _ = self
                .db(move |s| s.finish_attempt(&aid, &outcome, chrono::Utc::now()))
                .await;
        }
    }

    async fn pending_review_run(&self, ctx: &ConnCtx, run: &str) -> R<RunRow> {
        let row = self.resolve_run(run).await?;
        self.authorize_run(ctx, &row, false).await?;
        if row.state != RunState::PendingReview {
            return Err(rpc(
                INVALID_REQUEST,
                format!("the run is {}, not pending_review", row.state),
            ));
        }
        Ok(row)
    }

    /// `accept_run`: `pending_review -> succeeded`. With `merge`, the run's branch is first
    /// merged into the base checkout; a refused or conflicting merge leaves the run at the
    /// gate. The worktree is kept when the run made changes that are not merged or pushed
    /// (see `remove_accepted_worktree`); `worktrees prune` removes it later.
    ///
    /// The work runs in its own task, so a dropped request cannot leave a merge done and the
    /// run still at the gate.
    pub async fn accept_run(&self, ctx: &ConnCtx, p: AcceptParams) -> R<AcceptResult> {
        let (this, ctx) = (self.clone(), ctx.clone());
        tokio::spawn(async move { this.accept_run_inner(&ctx, p).await })
            .await
            .map_err(crate::dispatch::internal)?
    }

    async fn accept_run_inner(&self, ctx: &ConnCtx, p: AcceptParams) -> R<AcceptResult> {
        let id = self.resolve_run(&p.run).await?.id;
        // Accept and reject of one run take turns; whoever comes second sees the new state.
        let _turn = self.lock_run(LockKind::Review, &id).await;
        let row = self.pending_review_run(ctx, &id).await?;
        let mut merged = None;
        let mut note = None;
        if p.merge {
            let done = self.merge_run_branch(&row).await?;
            merged = done.as_ref().map(|(m, _)| *m);
            note = Some(match &done {
                Some((m, committed)) => {
                    let how = match m {
                        worktree::Merged::FastForward => "merged by fast-forward",
                        worktree::Merged::MergeCommit => "merged with a merge commit",
                    };
                    match committed {
                        Some(sha) => format!("committed uncommitted work as {sha}; {how}"),
                        None => how.to_string(),
                    }
                }
                None => "merge was requested but the run has no worktree branch (isolation none, or its untouched worktree was removed); nothing to merge".to_string(),
            });
        }
        let merged = merged.is_some();
        self.emit(
            &row.session_id,
            Some(&row.id),
            EventType::ReviewAccepted,
            json!({"actor": ctx.actor(), "merged": merged}),
        )
        .await;
        let outcome = Outcome {
            to: RunState::Succeeded,
            error_kind: None,
            result_json: None,
            reason: Some("review accepted".into()),
            flag_account: false,
            limit: None,
            control: None,
        };
        if !self.finish(&row.id, outcome).await {
            return Err(rpc(INVALID_REQUEST, "the run changed state; try again"));
        }
        self.remove_accepted_worktree(&row.id).await;
        let mut result = AcceptResult {
            ok: true,
            merged,
            branch: None,
            merge_command: None,
            note,
        };
        if !merged
            && let (Some(branch), Some(repo)) = (row.branch.clone(), row.worktree_repo.clone())
        {
            let (r, b) = (std::path::PathBuf::from(&repo), branch.clone());
            if self
                .blocking(move || worktree::branch_exists(&r, &b))
                .await
                .unwrap_or(false)
            {
                result.merge_command = Some(worktree::merge_command(
                    std::path::Path::new(&repo),
                    &branch,
                ));
                result.branch = Some(branch);
            }
        }
        Ok(result)
    }

    /// Merges the run's branch into its base checkout, one merge per repository at a time.
    /// `Ok(None)` when the run has no branch to merge; an error means nothing changed.
    async fn merge_run_branch(
        &self,
        row: &RunRow,
    ) -> R<Option<(worktree::Merged, Option<String>)>> {
        let (Some(branch), Some(repo), Some(base)) = (
            row.branch.clone(),
            row.worktree_repo.clone(),
            row.worktree_base.clone(),
        ) else {
            return Ok(None);
        };
        let rid = row.id.clone();
        let created = self
            .db(move |s| s.first_event_of_type(&rid, &EventType::WorktreeCreated))
            .await?;
        let base_branch = match created.as_ref().and_then(|e| e.data.get("base_branch")) {
            Some(Value::String(b)) => worktree::BaseBranch::Named(b.clone()),
            Some(Value::Null) => worktree::BaseBranch::Detached,
            _ => worktree::BaseBranch::Unknown,
        };
        let title = commit_title(row.name.as_deref(), row.prompt.as_deref());
        let message = format!("merge: {title} ({})", worktree::short_id(&row.id));
        let work_message = format!("{title} ({})", worktree::short_id(&row.id));
        let wt = row.worktree_path.clone().map(std::path::PathBuf::from);
        let repo = std::path::PathBuf::from(repo);
        let key = std::fs::canonicalize(&repo).unwrap_or_else(|_| repo.clone());
        let _repo_turn = self.lock_run(LockKind::Repo, &key.to_string_lossy()).await;
        if !self
            .blocking({
                let (repo, branch) = (repo.clone(), branch.clone());
                move || worktree::branch_exists(&repo, &branch)
            })
            .await?
        {
            return Ok(None);
        }
        self.blocking(move || {
            // Work the run left uncommitted is its output: commit it, then merge.
            let committed = match wt.filter(|w| w.is_dir()) {
                Some(wt) => worktree::commit_all(&wt, &work_message)?,
                None => None,
            };
            worktree::merge_branch(&repo, &branch, &base_branch, &base, &message)
                .map(|m| Some((m, committed)))
        })
        .await?
        .map_err(|e| rpc(INVALID_REQUEST, e))
    }

    /// `reject_run`: sends `feedback` on the run's native session (resuming it) and moves
    /// `pending_review -> running`.
    pub async fn reject_run(&self, ctx: &ConnCtx, p: RejectParams) -> R<AckResult> {
        if p.feedback.trim().is_empty() {
            return Err(rpc(
                so_core::proto::INVALID_PARAMS,
                "feedback must not be empty",
            ));
        }
        let id = self.resolve_run(&p.run).await?.id;
        let _turn = self.lock_run(LockKind::Review, &id).await;
        let row = self.pending_review_run(ctx, &id).await?;
        let _ = self
            .store_message(
                &row.session_id,
                ctx.run_id.as_deref(),
                Some(&row.id),
                MessageKind::Message,
                &p.feedback,
                true,
            )
            .await;
        match self
            .resume_finished(&row, &p.feedback, "review rejected", None, ctx.actor())
            .await?
        {
            Resumed::Skipped => Err(rpc(INVALID_REQUEST, "the run changed state; try again")),
            Resumed::Started | Resumed::Queued => Ok(AckResult { ok: true }),
        }
    }

    /// After an accepted review a kept worktree is removed once its branch is merged or
    /// pushed and nothing is left uncommitted (SPEC 7.3).
    async fn remove_accepted_worktree(&self, run_id: &str) {
        let id = run_id.to_string();
        let Ok(Some(row)) = self.db(move |s| s.get_run(&id)).await else {
            return;
        };
        // A message may have resumed the run already; its worktree is in use again.
        if !row.state.is_terminal() {
            return;
        }
        let (Some(path), Some(branch), Some(base), Some(repo)) = (
            row.worktree_path.clone(),
            row.branch.clone(),
            row.worktree_base.clone(),
            row.worktree_repo.clone(),
        ) else {
            return;
        };
        let created = worktree::Created {
            path: std::path::PathBuf::from(&path),
            branch: branch.clone(),
            base,
            repo: std::path::PathBuf::from(repo),
        };
        let keep_target_dirs = self.config().worktrees.keep_target_dirs;
        let removed = self
            .blocking(move || {
                let target_dir = if keep_target_dirs {
                    None
                } else {
                    super::target_dir::read_target_dir(&created.path)
                };
                let removed = if created.path.is_dir() && worktree::merged_or_pushed(&created) {
                    // `remove` without force refuses a tree with local changes.
                    worktree::remove(&created, false).is_ok()
                } else {
                    false
                };
                if let Some(target) = target_dir {
                    super::target_dir::delete_target_dir(&target);
                }
                removed
            })
            .await
            .unwrap_or(false);
        if removed {
            self.emit(
                &row.session_id,
                Some(run_id),
                EventType::WorktreeRemoved,
                json!({"path": path, "branch": branch, "reason": "merged or pushed"}),
            )
            .await;
        }
    }
}

/// The run's name (or the first line of its prompt) for a merge commit: no control
/// characters, at most 60 characters.
fn commit_title(name: Option<&str>, prompt: Option<&str>) -> String {
    let raw = name
        .or_else(|| prompt.and_then(|p| p.lines().find(|l| !l.trim().is_empty())))
        .unwrap_or_default();
    let clean: String = raw.chars().filter(|c| !c.is_control()).take(60).collect();
    let clean = clean.trim();
    if clean.is_empty() {
        "run".into()
    } else {
        clean.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_titles_are_one_clean_short_line() {
        assert_eq!(commit_title(Some("a\x1b[31mb\nc\td"), None), "a[31mbcd");
        assert_eq!(commit_title(Some(&"x".repeat(100)), None).len(), 60);
        assert_eq!(
            commit_title(None, Some("\n  first line\nsecond")),
            "first line"
        );
        assert_eq!(commit_title(Some("\x07"), None), "run");
        assert_eq!(commit_title(None, None), "run");
    }

    #[test]
    fn ci_green_only_when_every_check_is_ok() {
        let ok = r#"[{"name":"a","state":"SUCCESS"},{"name":"b","state":"SKIPPED"},{"name":"c","state":"NEUTRAL"}]"#;
        assert!(ci_verdict(ok).is_ok());
        let bad = r#"[{"name":"a","state":"SUCCESS"},{"name":"b","state":"FAILURE"},{"name":"c","state":"PENDING"}]"#;
        let e = ci_verdict(bad).unwrap_err();
        assert!(e.contains("b (FAILURE)") && e.contains("c (PENDING)") && !e.contains("a ("));
        assert!(ci_verdict("[]").is_err());
        assert!(ci_verdict("oops").is_err());
    }

    #[test]
    fn threads_need_resolution_and_no_changes_requested() {
        let t = |decision: &str, resolved: &[bool]| {
            let nodes: Vec<Value> = resolved.iter().map(|r| json!({"isResolved": r})).collect();
            json!({"data": {"repository": {"pullRequest": {
                "reviewDecision": decision, "reviewThreads": {"nodes": nodes}}}}})
            .to_string()
        };
        assert!(threads_verdict(&t("APPROVED", &[true, true])).is_ok());
        assert!(threads_verdict(&t("", &[])).is_ok());
        let e = threads_verdict(&t("CHANGES_REQUESTED", &[true, false])).unwrap_err();
        assert!(e.contains("1 unresolved") && e.contains("changes requested"));
        assert!(threads_verdict(r#"{"data":{"repository":{"pullRequest":null}}}"#).is_err());
        let more = json!({"data": {"repository": {"pullRequest": {"reviewDecision": "",
            "reviewThreads": {"pageInfo": {"hasNextPage": true}, "nodes": []}}}}});
        assert!(
            threads_verdict(&more.to_string())
                .unwrap_err()
                .contains("100")
        );
    }

    #[test]
    fn pr_number_parsing() {
        assert_eq!(parse_pr_number(r#"{"number": 42}"#), Ok(42));
        assert!(parse_pr_number("{}").is_err());
    }

    #[test]
    fn actions_job_id_parsing() {
        assert_eq!(
            parse_actions_job_id("https://github.com/org/repo/actions/runs/12345/job/67890"),
            Some("67890")
        );
        assert_eq!(
            parse_actions_job_id(
                "https://github.com/org/repo/actions/runs/12345/job/67890?check_suite_focus=true#step:5:1"
            ),
            Some("67890")
        );
        assert_eq!(
            parse_actions_job_id("https://github.com/org/repo/actions/runs/12345/job/67890/"),
            Some("67890")
        );
        assert_eq!(
            parse_actions_job_id("https://codecov.io/gh/org/repo/commit/abc"),
            None
        );
        assert_eq!(
            parse_actions_job_id("https://github.com/org/repo/actions/runs/notnum/job/67890"),
            None
        );
        assert_eq!(parse_actions_job_id(""), None);
    }

    #[test]
    fn blocked_report_shape() {
        let v = serde_json::to_value(so_core::RunReport::blocked(
            vec!["ci: mismatched types".into()],
            so_core::ReportSource::Gate,
        ))
        .unwrap();
        assert_eq!(v["status"], "blocked");
        assert_eq!(v["blockers"], json!(["ci: mismatched types"]));
        assert_eq!(v["source"], "gate");
    }

    #[tokio::test]
    async fn a_background_process_holding_the_pipes_does_not_stall_a_check() {
        let dir = std::env::temp_dir();
        let started = std::time::Instant::now();
        let c = check_cmd(
            "cmd:bg",
            "sleep 30 & echo ok",
            &dir,
            Duration::from_secs(20),
        )
        .await;
        assert!(c.ok, "{c:?}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn a_detached_background_process_survives_a_clean_exit() {
        let dir = std::env::temp_dir();
        let marker = dir.join(format!("so-detached-{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        // Output redirected away: the pipes close with the shell, so there is nothing to
        // clean up and the daemon-like helper keeps running.
        let cmd = format!(
            "(sleep 1; touch {}) >/dev/null 2>&1 </dev/null & echo ok",
            marker.display()
        );
        let c = check_cmd("cmd:detached", &cmd, &dir, Duration::from_secs(20)).await;
        assert!(c.ok, "{c:?}");
        for _ in 0..200 {
            if marker.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(marker.exists(), "the detached process was killed");
        let _ = std::fs::remove_file(&marker);
    }

    #[test]
    fn a_stat_line_state_is_read_after_the_last_paren() {
        // comm may contain spaces and parens; the state follows the last ')'.
        assert_eq!(stat_state("42 (sleep) Z 1 42 42 0"), Some('Z'));
        assert_eq!(stat_state("42 (a (b) c) S 1 42 42 0"), Some('S'));
        assert_eq!(stat_state("42 (x) Z"), Some('Z'));
        assert_eq!(stat_state("garbage"), None);
    }

    /// The state letter of a `/proc/<pid>/stat` line, read after the last `)` because
    /// the parenthesised comm may itself contain spaces or parens.
    fn stat_state(stat: &str) -> Option<char> {
        let after_comm = &stat[stat.rfind(')')? + 1..];
        after_comm.trim_start().chars().next()
    }

    /// A killed child stays a zombie until its parent reaps it. Without an init process
    /// (as in a container) nobody does, and `kill(pid, 0)` still succeeds on a zombie, so
    /// on Linux a zombie counts as gone.
    fn grandchild_gone(pid: u32) -> bool {
        if is_zombie(pid) {
            return true;
        }
        let p = rustix::process::Pid::from_raw(pid as i32).unwrap();
        rustix::process::test_kill_process(p).is_err()
    }

    #[cfg(target_os = "linux")]
    fn is_zombie(pid: u32) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .is_ok_and(|stat| stat_state(&stat) == Some('Z'))
    }

    #[cfg(not(target_os = "linux"))]
    fn is_zombie(_pid: u32) -> bool {
        false
    }

    #[tokio::test]
    async fn a_timeout_kills_the_whole_process_group() {
        let dir = std::env::temp_dir();
        let pidfile = dir.join(format!("so-grandchild-{}", std::process::id()));
        let _ = std::fs::remove_file(&pidfile);
        let cmd = format!("sleep 30 & echo $! > {}; wait", pidfile.display());
        let t = check_cmd("cmd:slow", &cmd, &dir, Duration::from_millis(500)).await;
        assert!(!t.ok && t.detail.contains("timed out"));
        let pid: u32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // The grandchild must go too; poll until it does.
        for _ in 0..200 {
            if grandchild_gone(pid) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(grandchild_gone(pid), "the grandchild survived the timeout");
        let _ = std::fs::remove_file(&pidfile);
    }

    #[tokio::test]
    async fn output_is_capped() {
        let dir = std::env::temp_dir();
        let c = check_cmd(
            "cmd:loud",
            "head -c 300000 /dev/zero | tr '\\0' x; exit 1",
            &dir,
            Duration::from_secs(20),
        )
        .await;
        assert!(!c.ok);
        assert!(c.detail.chars().count() < 1000, "{}", c.detail.len());
    }

    #[tokio::test]
    async fn cmd_checks_pass_fail_and_time_out() {
        let dir = std::env::temp_dir();
        let long = Duration::from_secs(5);
        assert!(check_cmd("cmd:true", "true", &dir, long).await.ok);
        let f = check_cmd("cmd:x", "echo boom >&2; exit 3", &dir, long).await;
        assert!(!f.ok && f.detail.contains("exited with 3") && f.detail.contains("boom"));
        let t = check_cmd("cmd:sleep", "sleep 5", &dir, Duration::from_millis(100)).await;
        assert!(!t.ok && t.detail.contains("timed out"));
    }

    #[tokio::test]
    async fn accepted_worktrees_are_only_removed_for_terminal_runs() {
        use super::super::testutil::{insert_run, manager};
        let (m, dir) = manager();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let st = worktree::git_command(&repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@e"])
                .args(args)
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["commit", "-q", "--allow-empty", "-m", "init"]);
        let info = worktree::repo_info(&repo).unwrap();
        let created = worktree::create(
            &info,
            &dir.path().join("wt").to_string_lossy(),
            "so/",
            "x",
            "0123456789abcdef",
        )
        .unwrap();
        let row = insert_run(&m, RunState::Running);
        let patch = RunPatch {
            worktree_path: Some(Some(created.path.to_string_lossy().into_owned())),
            branch: Some(Some(created.branch.clone())),
            worktree_base: Some(Some(created.base.clone())),
            worktree_repo: Some(Some(created.repo.to_string_lossy().into_owned())),
            ..RunPatch::default()
        };
        m.store().patch_run(&row.id, &patch).unwrap();
        // Resumed meanwhile (running): the worktree is in use and stays.
        m.remove_accepted_worktree(&row.id).await;
        assert!(created.path.is_dir());
        // Terminal and merged (nothing was committed): removed.
        let finish = so_store::FinishPatch::default();
        m.store()
            .finish_run(&row.id, RunState::Running, RunState::Succeeded, &finish)
            .unwrap();
        m.remove_accepted_worktree(&row.id).await;
        assert!(!created.path.exists());
    }
}
