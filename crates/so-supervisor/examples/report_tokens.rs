//! Measures `get_run` and `wait_agent` response token sizes before and after run reports
//! on real runs from a read-only copy of `state.db`.
//!
//! Never writes to the live database and never prints result text, prompts, or API tokens.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use so_core::config::Report as ReportConfig;
use so_core::expand_tilde;
use so_core::proto::{MessageView, RunView, UsageTotals};
use so_core::report::{Checkpoint, ReportSource, ReportStatus};
use so_core::{EventType, RunState};
use so_mcp::compact;
use so_store::{RunRow, Store};
use so_supervisor::services::clairic;

const DEFAULT_DB_PATH: &str = "~/.config/superorchestrator/state.db";
const RUN_LIMIT: usize = 10;
const RECENT_EVENTS: usize = 50;
const ALL_EVENTS: usize = 1_000_000;

type BoxResult<T> = Result<T, Box<dyn std::error::Error>>;

enum Tokenizer {
    TiktokenO200k,
    CharsDiv4,
}

impl Tokenizer {
    fn detect() -> Self {
        let ok = Command::new("python3")
            .args(["-c", "import tiktoken; tiktoken.get_encoding('o200k_base')"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            Self::TiktokenO200k
        } else {
            Self::CharsDiv4
        }
    }

    fn label(&self) -> &'static str {
        match self {
            Self::TiktokenO200k => "tiktoken (o200k_base)",
            Self::CharsDiv4 => "chars/4 (tiktoken unavailable)",
        }
    }

    fn count_batch(&self, texts: &[String]) -> BoxResult<Vec<usize>> {
        match self {
            Self::CharsDiv4 => Ok(texts
                .iter()
                .map(|s| s.chars().count().div_ceil(4))
                .collect()),
            Self::TiktokenO200k => {
                let mut child = Command::new("python3")
                    .args([
                        "-c",
                        "import json, sys, tiktoken; enc = tiktoken.get_encoding('o200k_base'); print(json.dumps([len(enc.encode(t)) for t in json.load(sys.stdin)]))",
                    ])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()?;
                if let Some(mut stdin) = child.stdin.take() {
                    serde_json::to_writer(&mut stdin, texts)?;
                }
                let output = child.wait_with_output()?;
                if !output.status.success() {
                    return Err(format!(
                        "tiktoken failed: {}",
                        String::from_utf8_lossy(&output.stderr)
                    )
                    .into());
                }
                Ok(serde_json::from_slice(&output.stdout)?)
            }
        }
    }
}

struct RowStats {
    id_prefix: String,
    status: ReportStatus,
    source: ReportSource,
    get_before: usize,
    get_after: usize,
    wait_before: usize,
    wait_after: usize,
    clairic_input_tokens: Option<u64>,
    cost_usd: Option<f64>,
}

fn format_status(s: ReportStatus) -> &'static str {
    match s {
        ReportStatus::Done => "done",
        ReportStatus::Blocked => "blocked",
        ReportStatus::Partial => "partial",
        ReportStatus::Failed => "failed",
        ReportStatus::Unknown => "unknown",
    }
}

fn format_source(s: ReportSource) -> &'static str {
    match s {
        ReportSource::Child => "child",
        ReportSource::Clairic => "clairic",
        ReportSource::Gate => "gate",
        ReportSource::None => "none",
    }
}

fn build_raw_run_view(
    store: &Store,
    row: &RunRow,
    checkpoints: Vec<Checkpoint>,
) -> BoxResult<Value> {
    let events = store.list_events_by_run(&row.id, ALL_EVENTS)?;
    let mut usage = UsageTotals::default();
    for e in events.iter().filter(|e| e.event_type == EventType::Usage) {
        usage.input_tokens += e.data["input_tokens"].as_u64().unwrap_or(0);
        usage.output_tokens += e.data["output_tokens"].as_u64().unwrap_or(0);
        usage.cost += e.data["cost"].as_f64().unwrap_or(0.0);
    }
    let skip = events.len().saturating_sub(RECENT_EVENTS);
    let recent_events = events.into_iter().skip(skip).collect();
    let messages = store
        .list_messages_by_run(&row.id, ALL_EVENTS)?
        .into_iter()
        .map(|m| MessageView {
            id: m.id,
            from_run: m.from_run,
            to_run: m.to_run,
            kind: m.kind,
            body: m.body,
            created_at: m.created_at,
        })
        .collect();

    let view = RunView {
        run_id: row.id.clone(),
        session_id: row.session_id.clone(),
        state: row.state,
        harness: Some(row.harness),
        account: row.account.clone(),
        model: row.model.clone(),
        recent_events,
        result: row
            .result_json
            .as_deref()
            .and_then(|r| serde_json::from_str(r).ok()),
        checkpoints,
        report: None,
        usage,
        worktree: row.worktree_path.clone(),
        branch: row.branch.clone(),
        diff: None,
        join_command: None,
        join_cwd: None,
        join_env: Vec::new(),
        name: row.name.clone(),
        depth: u32::try_from(row.depth).unwrap_or(0),
        parent_run: row.parent_run_id.clone(),
        error_kind: row.error_kind,
        cwd: row.cwd.clone(),
        created_at: Some(row.created_at),
        finished_at: row.finished_at,
        messages,
    };
    Ok(serde_json::to_value(view)?)
}

/// Reproduces the pre-epic compact `get_run` view (all `compact::run_view` pruning/filtering,
/// no `report`, and full untruncated `result`).
///
/// `compact::project("get_run", verbose: true)` returns the uncompacted raw record, whereas
/// pre-epic `get_run` ran `compact::run_view` with `result` preserved in full. We reproduce
/// that exact shape by running `compact::run_view` on the record without `report` or `result`,
/// then re-attaching the full `result` value.
fn get_run_before_view(raw_no_report: &Value) -> Value {
    let mut base = raw_no_report.clone();
    let full_result = base.as_object_mut().and_then(|m| m.remove("result"));
    let mut compacted = compact::run_view(base, false);
    if let (Some(res), Some(obj)) = (
        full_result.filter(|r| !r.is_null()),
        compacted.as_object_mut(),
    ) {
        obj.insert("result".into(), res);
    }
    compacted
}

/// Reproduces the pre-epic `wait_agent` finished-run view using `wait_run_view(..., verbose: true)`
/// on the record with `report` absent, wrapped in `compact::wait_view`.
fn wait_agent_before_view(raw_no_report: &Value) -> Value {
    let finished = compact::wait_run_view(raw_no_report.clone(), true);
    compact::wait_view(&json!({}), vec![finished])
}

fn median_usize(values: &[usize]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let mid = sorted.len() / 2;
    if sorted.len().is_multiple_of(2) {
        (sorted[mid - 1] + sorted[mid]) as f64 / 2.0
    } else {
        sorted[mid] as f64
    }
}

fn median_f64(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let mid = sorted.len() / 2;
    if sorted.len().is_multiple_of(2) {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    } else {
        sorted[mid]
    }
}

fn pct_reduction(before: usize, after: usize) -> f64 {
    if before == 0 {
        return 0.0;
    }
    ((before as f64 - after as f64) / before as f64) * 100.0
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> BoxResult<()> {
    let db_arg = std::env::args()
        .nth(1)
        .unwrap_or_else(|| DEFAULT_DB_PATH.to_string());
    let src_db: PathBuf = expand_tilde(&db_arg)?;
    if !src_db.exists() {
        return Err(format!("database not found: {}", src_db.display()).into());
    }

    let tmp_dir = tempfile::tempdir()?;
    let copy_db = tmp_dir.path().join("state.db");
    std::fs::copy(&src_db, &copy_db)?;
    for suffix in ["-wal", "-shm"] {
        let src_sidecar = PathBuf::from(format!("{}{}", src_db.display(), suffix));
        if src_sidecar.exists() {
            let dst_sidecar = tmp_dir.path().join(format!("state.db{suffix}"));
            let _ = std::fs::copy(&src_sidecar, &dst_sidecar);
        }
    }
    // Migrate only the temp copy if the live DB is on an older schema (e.g., pre-V10 without
    // `checkpoints_json`/`report_json`), then reopen the temp copy read-only.
    drop(Store::open(&copy_db)?);
    let store = Store::open_read_only(&copy_db)?;

    let recent = store.list_recent_runs(1000)?;
    let selected: Vec<RunRow> = recent
        .into_iter()
        .filter(|r| {
            matches!(
                r.state,
                RunState::Succeeded | RunState::Failed | RunState::PendingReview
            ) && r
                .result_json
                .as_deref()
                .is_some_and(|s| s.chars().count() > 300)
        })
        .take(RUN_LIMIT)
        .collect();

    if selected.is_empty() {
        return Err("no matching runs found in state.db".into());
    }

    let tokenizer = Tokenizer::detect();
    let cfg = ReportConfig::default();
    let http = reqwest::Client::new();

    let mut payloads = Vec::with_capacity(selected.len() * 4);
    let mut meta = Vec::with_capacity(selected.len());

    for row in &selected {
        let checkpoints: Vec<Checkpoint> = row
            .checkpoints_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let raw_before = build_raw_run_view(&store, row, checkpoints.clone())?;

        let get_before = get_run_before_view(&raw_before);
        let wait_before = wait_agent_before_view(&raw_before);

        let extraction = clairic::extract_report(
            &http,
            &cfg,
            clairic::DEFAULT_BASE_URL,
            row.result_json.as_deref(),
            None,
            &checkpoints,
        )
        .await;

        let mut raw_after = raw_before;
        if let Some(obj) = raw_after.as_object_mut() {
            obj.insert("report".into(), serde_json::to_value(&extraction.report)?);
        }
        let get_after = compact::run_view(raw_after.clone(), false);
        let wait_after =
            compact::wait_view(&json!({}), vec![compact::wait_run_view(raw_after, false)]);

        payloads.push(serde_json::to_string(&get_before)?);
        payloads.push(serde_json::to_string(&get_after)?);
        payloads.push(serde_json::to_string(&wait_before)?);
        payloads.push(serde_json::to_string(&wait_after)?);

        let clairic_input_tokens = extraction
            .event_data
            .get("input_tokens")
            .and_then(Value::as_u64);
        let cost_usd = extraction
            .event_data
            .get("cost_usd")
            .and_then(Value::as_f64);
        let id_prefix: String = row.id.chars().take(8).collect();
        if extraction.report.source == ReportSource::None
            && let Some(err) = extraction.event_data.get("error").and_then(Value::as_str)
        {
            eprintln!("warn: {id_prefix} fail-open: {err}");
        }

        meta.push((
            id_prefix,
            extraction.report.status,
            extraction.report.source,
            clairic_input_tokens,
            cost_usd,
        ));
    }

    let counts = tokenizer.count_batch(&payloads)?;
    let mut rows = Vec::with_capacity(meta.len());
    for (i, (id_prefix, status, source, clairic_input_tokens, cost_usd)) in
        meta.into_iter().enumerate()
    {
        let base = i * 4;
        rows.push(RowStats {
            id_prefix,
            status,
            source,
            get_before: counts[base],
            get_after: counts[base + 1],
            wait_before: counts[base + 2],
            wait_after: counts[base + 3],
            clairic_input_tokens,
            cost_usd,
        });
    }

    let mut out = std::io::stdout().lock();
    writeln!(out, "Tokenizer: {}", tokenizer.label())?;
    writeln!(out, "Runs measured: {}\n", rows.len())?;
    writeln!(
        out,
        "| run | status | source | get_run before | get_run after | wait_agent before | wait_agent after | clairic_in | cost_usd |"
    )?;
    writeln!(
        out,
        "| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |"
    )?;

    for r in &rows {
        let in_tok = r
            .clairic_input_tokens
            .map_or_else(|| "-".to_string(), |n| n.to_string());
        let cost = r
            .cost_usd
            .map_or_else(|| "-".to_string(), |c| format!("${c:.6}"));
        writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            r.id_prefix,
            format_status(r.status),
            format_source(r.source),
            r.get_before,
            r.get_after,
            r.wait_before,
            r.wait_after,
            in_tok,
            cost,
        )?;
    }

    let sum_gb: usize = rows.iter().map(|r| r.get_before).sum();
    let sum_ga: usize = rows.iter().map(|r| r.get_after).sum();
    let sum_wb: usize = rows.iter().map(|r| r.wait_before).sum();
    let sum_wa: usize = rows.iter().map(|r| r.wait_after).sum();
    let sum_in: u64 = rows.iter().filter_map(|r| r.clairic_input_tokens).sum();
    let sum_cost: f64 = rows.iter().filter_map(|r| r.cost_usd).sum();

    writeln!(
        out,
        "| **Total** | | | **{}** | **{} ({:.1}% saved)** | **{}** | **{} ({:.1}% saved)** | **{}** | **${:.6}** |",
        sum_gb,
        sum_ga,
        pct_reduction(sum_gb, sum_ga),
        sum_wb,
        sum_wa,
        pct_reduction(sum_wb, sum_wa),
        sum_in,
        sum_cost,
    )?;

    let med_gb = median_usize(&rows.iter().map(|r| r.get_before).collect::<Vec<_>>());
    let med_ga = median_usize(&rows.iter().map(|r| r.get_after).collect::<Vec<_>>());
    let med_wb = median_usize(&rows.iter().map(|r| r.wait_before).collect::<Vec<_>>());
    let med_wa = median_usize(&rows.iter().map(|r| r.wait_after).collect::<Vec<_>>());
    let in_vals: Vec<usize> = rows
        .iter()
        .filter_map(|r| r.clairic_input_tokens.and_then(|v| usize::try_from(v).ok()))
        .collect();
    let cost_vals: Vec<f64> = rows.iter().filter_map(|r| r.cost_usd).collect();

    let med_in = if in_vals.is_empty() {
        "-".to_string()
    } else {
        format!("{:.0}", median_usize(&in_vals))
    };
    let med_cost = if cost_vals.is_empty() {
        "-".to_string()
    } else {
        format!("${:.6}", median_f64(&cost_vals))
    };

    writeln!(
        out,
        "| **Median** | | | **{med_gb:.0}** | **{med_ga:.0}** | **{med_wb:.0}** | **{med_wa:.0}** | **{med_in}** | **{med_cost}** |"
    )?;

    Ok(())
}
