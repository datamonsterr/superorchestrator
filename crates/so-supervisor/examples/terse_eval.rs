//! Compares subagent final messages written in free prose against terse `RunReport` JSON
//! on a fixed set of runs from a read-only copy of `state.db`.
//!
//! Never writes to the live database and never prints result text, prompts, or API tokens.

#[path = "common/mod.rs"]
mod common;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;

use chrono::Utc;
use common::{
    ALL_EVENTS, BoxResult, DEFAULT_DB_PATH, Tokenizer, format_source, format_status, median_usize,
    open_read_only_copy,
};
use serde::Deserialize;
use serde_json::Value;
use so_core::EventType;
use so_core::config::Report as ReportConfig;
use so_core::report::{Checkpoint, ReportSource, ReportStatus, RunReport, TestCounts};
use so_store::{RunRow, Store};
use so_supervisor::services::clairic;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Variant {
    Prose,
    Terse,
}

impl Variant {
    fn as_str(self) -> &'static str {
        match self {
            Self::Prose => "prose",
            Self::Terse => "terse",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct Expected {
    status: Vec<ReportStatus>,
    #[serde(default)]
    checkpoints: BTreeMap<String, bool>,
    blockers: bool,
    #[serde(default)]
    tests: Option<TestCounts>,
}

#[derive(Debug, Clone, Deserialize)]
struct EvalCase {
    case: String,
    variant: Variant,
    run_id: String,
    #[serde(default)]
    checkpoints: Vec<Checkpoint>,
    expected: Expected,
}

#[derive(Debug, Clone)]
struct RunScores {
    status_ok: bool,
    checkpoints_matched: usize,
    checkpoints_total: usize,
    blockers_ok: bool,
    tests_ok: Option<bool>,
}

#[derive(Debug, Clone)]
struct EvalRow {
    case: String,
    variant: Variant,
    source: ReportSource,
    status: ReportStatus,
    scores: RunScores,
    final_tokens: usize,
    out_tokens: Option<u64>,
    clairic_in: Option<u64>,
    cost_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
struct VariantSummary {
    variant: Variant,
    runs: usize,
    sum_final_tokens: usize,
    median_final_tokens: f64,
    sum_out_tokens: Option<u64>,
    status_ok: usize,
    checkpoints_matched: usize,
    checkpoints_total: usize,
    blockers_ok: usize,
    tests_ok: usize,
    tests_total: usize,
    total_clairic_cost: f64,
}

fn parse_args<I>(args: I) -> BoxResult<(String, String)>
where
    I: IntoIterator<Item = String>,
{
    let mut cases_path: Option<String> = None;
    let mut db_path: Option<String> = None;
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        if arg == "--db" {
            let val = iter
                .next()
                .ok_or("missing value after --db; usage: terse_eval <cases.json> [--db <path>]")?;
            db_path = Some(val);
        } else if let Some(val) = arg.strip_prefix("--db=") {
            db_path = Some(val.to_string());
        } else if arg.starts_with('-') {
            return Err(format!(
                "unknown flag `{arg}`; usage: terse_eval <cases.json> [--db <path>]"
            )
            .into());
        } else if cases_path.is_none() {
            cases_path = Some(arg);
        } else {
            return Err(format!(
                "unexpected argument `{arg}`; usage: terse_eval <cases.json> [--db <path>]"
            )
            .into());
        }
    }
    let cases =
        cases_path.ok_or("missing <cases.json>; usage: terse_eval <cases.json> [--db <path>]")?;
    Ok((
        cases,
        db_path.unwrap_or_else(|| DEFAULT_DB_PATH.to_string()),
    ))
}

fn load_cases(path: &Path) -> BoxResult<Vec<EvalCase>> {
    let raw = std::fs::read_to_string(path)?;
    let cases: Vec<EvalCase> = serde_json::from_str(&raw)?;
    if cases.is_empty() {
        return Err("cases.json contains no cases".into());
    }
    Ok(cases)
}

fn resolve_run(store: &Store, run_id_or_prefix: &str) -> BoxResult<RunRow> {
    if let Some(row) = store.get_run(run_id_or_prefix)? {
        return Ok(row);
    }
    Ok(store.get_run_by_prefix(run_id_or_prefix)?)
}

fn final_text(result_json: Option<&str>) -> String {
    let Some(raw) = result_json else {
        return String::new();
    };
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::String(s)) => s,
        Ok(Value::Null) => String::new(),
        _ => raw.to_string(),
    }
}

fn usage_output_tokens(store: &Store, run_id: &str) -> BoxResult<Option<u64>> {
    let events = store.list_events_by_run(run_id, ALL_EVENTS)?;
    let sum: u64 = events
        .iter()
        .filter(|e| e.event_type == EventType::Usage)
        .filter_map(|e| e.data["output_tokens"].as_u64())
        .sum();
    Ok((sum > 0).then_some(sum))
}

fn score_report(report: &RunReport, expected: &Expected) -> RunScores {
    let status_ok = expected.status.contains(&report.status);

    let checkpoints_total = expected.checkpoints.len();
    let checkpoints_matched = expected
        .checkpoints
        .iter()
        .filter(|(id, exp_met)| {
            report
                .checkpoints
                .iter()
                .find(|cp| cp.id == **id)
                .is_some_and(|cp| cp.met == **exp_met)
        })
        .count();

    let has_blockers = !report.blockers.is_empty();
    let blockers_ok = has_blockers == expected.blockers;

    let tests_ok = expected
        .tests
        .as_ref()
        .map(|exp| report.tests.as_ref() == Some(exp));

    RunScores {
        status_ok,
        checkpoints_matched,
        checkpoints_total,
        blockers_ok,
        tests_ok,
    }
}

fn summarize_variant(rows: &[EvalRow], variant: Variant) -> VariantSummary {
    let filtered: Vec<&EvalRow> = rows.iter().filter(|r| r.variant == variant).collect();
    let runs = filtered.len();
    let final_tok_vals: Vec<usize> = filtered.iter().map(|r| r.final_tokens).collect();
    let sum_final_tokens: usize = final_tok_vals.iter().sum();
    let median_final_tokens = median_usize(&final_tok_vals);

    let mut out_sum = 0u64;
    let mut has_out = false;
    for r in &filtered {
        if let Some(t) = r.out_tokens {
            out_sum += t;
            has_out = true;
        }
    }

    let status_ok = filtered.iter().filter(|r| r.scores.status_ok).count();
    let checkpoints_matched: usize = filtered.iter().map(|r| r.scores.checkpoints_matched).sum();
    let checkpoints_total: usize = filtered.iter().map(|r| r.scores.checkpoints_total).sum();
    let blockers_ok = filtered.iter().filter(|r| r.scores.blockers_ok).count();

    let mut tests_ok = 0usize;
    let mut tests_total = 0usize;
    for r in &filtered {
        if let Some(ok) = r.scores.tests_ok {
            tests_total += 1;
            if ok {
                tests_ok += 1;
            }
        }
    }

    let total_clairic_cost: f64 = filtered.iter().filter_map(|r| r.cost_usd).sum();

    VariantSummary {
        variant,
        runs,
        sum_final_tokens,
        median_final_tokens,
        sum_out_tokens: has_out.then_some(out_sum),
        status_ok,
        checkpoints_matched,
        checkpoints_total,
        blockers_ok,
        tests_ok,
        tests_total,
        total_clairic_cost,
    }
}

fn pct_change(from: usize, to: usize) -> Option<f64> {
    if from == 0 {
        return None;
    }
    Some(((to as f64 - from as f64) / from as f64) * 100.0)
}

fn fmt_acc(ok: usize, total: usize) -> String {
    if total == 0 {
        "-".to_string()
    } else {
        let pct = (ok as f64 / total as f64) * 100.0;
        format!("{pct:.1}% ({ok}/{total})")
    }
}

fn render_markdown(
    db_display: &str,
    tokenizer_label: &str,
    date_str: &str,
    rows: &[EvalRow],
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "DB: {db_display}");
    let _ = writeln!(out, "Tokenizer: {tokenizer_label}");
    let _ = writeln!(out, "Date: {date_str}\n");

    let _ = writeln!(
        out,
        "| case | variant | source | status | status_ok | checkpoints | blockers_ok | tests_ok | final_tokens | out_tokens | clairic_in | cost_usd |"
    );
    let _ = writeln!(
        out,
        "| --- | --- | --- | --- | --- | ---: | --- | --- | ---: | ---: | ---: | ---: |"
    );

    for r in rows {
        let tests_col = r
            .scores
            .tests_ok
            .map_or_else(|| "-".to_string(), |ok| ok.to_string());
        let out_col = r
            .out_tokens
            .map_or_else(|| "-".to_string(), |t| t.to_string());
        let clairic_col = r
            .clairic_in
            .map_or_else(|| "-".to_string(), |t| t.to_string());
        let cost_col = r
            .cost_usd
            .map_or_else(|| "-".to_string(), |c| format!("${c:.6}"));
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {}/{} | {} | {} | {} | {} | {} | {} |",
            r.case,
            r.variant.as_str(),
            format_source(r.source),
            format_status(r.status),
            r.scores.status_ok,
            r.scores.checkpoints_matched,
            r.scores.checkpoints_total,
            r.scores.blockers_ok,
            tests_col,
            r.final_tokens,
            out_col,
            clairic_col,
            cost_col,
        );
    }

    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| variant | runs | sum final_tokens | median final_tokens | sum out_tokens | status_acc | checkpoint_acc | blockers_acc | tests_acc | total_clairic_cost |"
    );
    let _ = writeln!(
        out,
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"
    );

    let prose = summarize_variant(rows, Variant::Prose);
    let terse = summarize_variant(rows, Variant::Terse);
    for s in [&prose, &terse] {
        let out_col = s
            .sum_out_tokens
            .map_or_else(|| "-".to_string(), |t| t.to_string());
        let _ = writeln!(
            out,
            "| {} | {} | {} | {:.0} | {} | {} | {} | {} | {} | ${:.6} |",
            s.variant.as_str(),
            s.runs,
            s.sum_final_tokens,
            s.median_final_tokens,
            out_col,
            fmt_acc(s.status_ok, s.runs),
            fmt_acc(s.checkpoints_matched, s.checkpoints_total),
            fmt_acc(s.blockers_ok, s.runs),
            fmt_acc(s.tests_ok, s.tests_total),
            s.total_clairic_cost,
        );
    }

    let change = match pct_change(prose.sum_final_tokens, terse.sum_final_tokens) {
        Some(pct) => format!("{pct:+.1}%"),
        None => "-".to_string(),
    };
    let _ = writeln!(
        out,
        "\nfinal_tokens change (terse vs prose): {change} ({} -> {})",
        prose.sum_final_tokens, terse.sum_final_tokens
    );

    out
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> BoxResult<()> {
    let (cases_arg, db_arg) = parse_args(std::env::args().skip(1))?;
    let cases = load_cases(Path::new(&cases_arg))?;

    let (_tmp_dir, store, src_db) = open_read_only_copy(&db_arg)?;
    let tokenizer = Tokenizer::detect();
    let cfg = ReportConfig::default();
    let http = reqwest::Client::new();

    struct PendingRun {
        case_entry: EvalCase,
        out_tokens: Option<u64>,
        extraction: clairic::ExtractionResult,
    }

    let mut texts = Vec::with_capacity(cases.len());
    let mut pending = Vec::with_capacity(cases.len());

    for entry in cases {
        let row = resolve_run(&store, &entry.run_id)?;
        let text = final_text(row.result_json.as_deref());
        let out_tokens = usage_output_tokens(&store, &row.id)?;
        let extraction = clairic::extract_report(
            &http,
            &cfg,
            clairic::DEFAULT_BASE_URL,
            row.result_json.as_deref(),
            None,
            &entry.checkpoints,
        )
        .await;

        if extraction.report.source == ReportSource::None
            && let Some(err) = extraction.event_data.get("error").and_then(Value::as_str)
        {
            let prefix: String = row.id.chars().take(8).collect();
            eprintln!("warn: {prefix} fail-open: {err}");
        }

        texts.push(text);
        pending.push(PendingRun {
            case_entry: entry,
            out_tokens,
            extraction,
        });
    }

    let counts = tokenizer.count_batch(&texts)?;
    let mut rows = Vec::with_capacity(pending.len());

    for (p, final_tokens) in pending.into_iter().zip(counts) {
        let report = &p.extraction.report;
        let scores = score_report(report, &p.case_entry.expected);
        let (clairic_in, cost_usd) = if report.source == ReportSource::Child {
            (Some(0), Some(0.0))
        } else {
            (
                p.extraction
                    .event_data
                    .get("input_tokens")
                    .and_then(Value::as_u64),
                p.extraction
                    .event_data
                    .get("cost_usd")
                    .and_then(Value::as_f64),
            )
        };
        rows.push(EvalRow {
            case: p.case_entry.case,
            variant: p.case_entry.variant,
            source: report.source,
            status: report.status,
            scores,
            final_tokens,
            out_tokens: p.out_tokens,
            clairic_in,
            cost_usd,
        });
    }

    let date_str = Utc::now().format("%Y-%m-%d").to_string();
    let md = render_markdown(
        &src_db.display().to_string(),
        tokenizer.label(),
        &date_str,
        &rows,
    );
    std::io::stdout().lock().write_all(md.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use so_core::report::CheckpointResult;
    use so_core::{Harness, Isolation, RunState, SessionKind};
    use so_store::SessionRow;

    fn make_report(
        status: ReportStatus,
        checkpoints: Vec<(&str, bool)>,
        blockers: Vec<&str>,
        tests: Option<(u64, u64)>,
    ) -> RunReport {
        RunReport {
            status,
            checkpoints: checkpoints
                .into_iter()
                .map(|(id, met)| CheckpointResult {
                    id: id.into(),
                    met,
                    evidence: String::new(),
                })
                .collect(),
            blockers: blockers.into_iter().map(String::from).collect(),
            pr_url: None,
            tests: tests.map(|(passed, failed)| TestCounts { passed, failed }),
            changed_files: Vec::new(),
            next: None,
            notes: None,
            source: ReportSource::Child,
        }
    }

    #[test]
    fn score_status_in_list_checkpoints_blockers_and_optional_tests() {
        let expected = Expected {
            status: vec![ReportStatus::Done, ReportStatus::Partial],
            checkpoints: BTreeMap::from([
                ("c1".into(), true),
                ("c2".into(), false),
                ("c3".into(), true),
            ]),
            blockers: false,
            tests: Some(TestCounts {
                passed: 4,
                failed: 1,
            }),
        };

        // c1 matches, c2 mismatches, c3 is missing -> 1/3; status partial is in list; blockers empty; tests match.
        let report = make_report(
            ReportStatus::Partial,
            vec![("c1", true), ("c2", true)],
            vec![],
            Some((4, 1)),
        );
        let scores = score_report(&report, &expected);
        assert!(scores.status_ok);
        assert_eq!(scores.checkpoints_matched, 1);
        assert_eq!(scores.checkpoints_total, 3);
        assert!(scores.blockers_ok);
        assert_eq!(scores.tests_ok, Some(true));

        // Status not in list, blockers present when false expected, tests mismatch.
        let bad_report = make_report(
            ReportStatus::Failed,
            vec![("c1", true), ("c2", false), ("c3", true)],
            vec!["missing key"],
            Some((3, 2)),
        );
        let bad_scores = score_report(&bad_report, &expected);
        assert!(!bad_scores.status_ok);
        assert_eq!(bad_scores.checkpoints_matched, 3);
        assert!(!bad_scores.blockers_ok);
        assert_eq!(bad_scores.tests_ok, Some(false));

        // Optional tests omitted -> tests_ok is None.
        let no_tests_expected = Expected {
            tests: None,
            ..expected
        };
        let no_tests_scores = score_report(&bad_report, &no_tests_expected);
        assert_eq!(no_tests_scores.tests_ok, None);
    }

    #[test]
    fn summary_aggregation_median_and_percent_change() {
        let rows = vec![
            EvalRow {
                case: "a".into(),
                variant: Variant::Prose,
                source: ReportSource::Clairic,
                status: ReportStatus::Done,
                scores: RunScores {
                    status_ok: true,
                    checkpoints_matched: 2,
                    checkpoints_total: 2,
                    blockers_ok: true,
                    tests_ok: Some(true),
                },
                final_tokens: 100,
                out_tokens: Some(120),
                clairic_in: Some(300),
                cost_usd: Some(0.000100),
            },
            EvalRow {
                case: "b".into(),
                variant: Variant::Prose,
                source: ReportSource::Clairic,
                status: ReportStatus::Partial,
                scores: RunScores {
                    status_ok: false,
                    checkpoints_matched: 1,
                    checkpoints_total: 2,
                    blockers_ok: true,
                    tests_ok: None,
                },
                final_tokens: 200,
                out_tokens: None,
                clairic_in: Some(400),
                cost_usd: Some(0.000200),
            },
            EvalRow {
                case: "c".into(),
                variant: Variant::Prose,
                source: ReportSource::None,
                status: ReportStatus::Unknown,
                scores: RunScores {
                    status_ok: false,
                    checkpoints_matched: 0,
                    checkpoints_total: 2,
                    blockers_ok: false,
                    tests_ok: Some(false),
                },
                final_tokens: 300,
                out_tokens: Some(330),
                clairic_in: None,
                cost_usd: None,
            },
            EvalRow {
                case: "a".into(),
                variant: Variant::Terse,
                source: ReportSource::Child,
                status: ReportStatus::Done,
                scores: RunScores {
                    status_ok: true,
                    checkpoints_matched: 2,
                    checkpoints_total: 2,
                    blockers_ok: true,
                    tests_ok: Some(true),
                },
                final_tokens: 40,
                out_tokens: None,
                clairic_in: Some(0),
                cost_usd: Some(0.0),
            },
            EvalRow {
                case: "b".into(),
                variant: Variant::Terse,
                source: ReportSource::Child,
                status: ReportStatus::Done,
                scores: RunScores {
                    status_ok: true,
                    checkpoints_matched: 2,
                    checkpoints_total: 2,
                    blockers_ok: true,
                    tests_ok: None,
                },
                final_tokens: 80,
                out_tokens: None,
                clairic_in: Some(0),
                cost_usd: Some(0.0),
            },
        ];

        let prose = summarize_variant(&rows, Variant::Prose);
        assert_eq!(prose.runs, 3);
        assert_eq!(prose.sum_final_tokens, 600);
        assert_eq!(prose.median_final_tokens, 200.0);
        assert_eq!(prose.sum_out_tokens, Some(450));
        assert_eq!(prose.status_ok, 1);
        assert_eq!(prose.checkpoints_matched, 3);
        assert_eq!(prose.checkpoints_total, 6);
        assert_eq!(prose.blockers_ok, 2);
        assert_eq!(prose.tests_ok, 1);
        assert_eq!(prose.tests_total, 2);
        assert!((prose.total_clairic_cost - 0.0003).abs() < 1e-12);

        let terse = summarize_variant(&rows, Variant::Terse);
        assert_eq!(terse.runs, 2);
        assert_eq!(terse.sum_final_tokens, 120);
        assert_eq!(terse.median_final_tokens, 60.0);
        assert_eq!(terse.sum_out_tokens, None);
        assert_eq!(terse.status_ok, 2);
        assert_eq!(terse.checkpoints_matched, 4);
        assert_eq!(terse.checkpoints_total, 4);
        assert_eq!(terse.blockers_ok, 2);
        assert_eq!(terse.tests_ok, 1);
        assert_eq!(terse.tests_total, 1);
        assert_eq!(terse.total_clairic_cost, 0.0);

        let pct = pct_change(prose.sum_final_tokens, terse.sum_final_tokens).unwrap();
        assert!((pct - (-80.0)).abs() < 1e-9);

        let md = render_markdown("state.db", "chars/4", "2026-12-02", &rows);
        assert!(md.contains("final_tokens change (terse vs prose): -80.0% (600 -> 120)"));
        assert!(md.contains("| terse | 2 | 120 | 60 | - | 100.0% (2/2) | 100.0% (4/4) | 100.0% (2/2) | 100.0% (1/1) | $0.000000 |"));
    }

    #[test]
    fn cases_json_parsing_and_prefix_run_lookup() {
        let json = r#"[
          {
            "case": "add-mul",
            "variant": "prose",
            "run_id": "abc123",
            "checkpoints": [{"id": "c1", "text": "Implemented add"}],
            "expected": {
              "status": ["done"],
              "checkpoints": {"c1": true, "c2": false},
              "blockers": false,
              "tests": {"passed": 4, "failed": 1}
            }
          },
          {
            "case": "add-mul",
            "variant": "terse",
            "run_id": "def456-full-id",
            "checkpoints": [{"id": "c1", "text": "Implemented add"}],
            "expected": {
              "status": ["done", "partial"],
              "checkpoints": {"c1": true},
              "blockers": true
            }
          }
        ]"#;

        let dir = tempfile::tempdir().unwrap();
        let cases_path = dir.path().join("cases.json");
        std::fs::write(&cases_path, json).unwrap();
        let cases = load_cases(&cases_path).unwrap();
        assert_eq!(cases.len(), 2);
        assert_eq!(cases[0].variant, Variant::Prose);
        assert_eq!(cases[0].run_id, "abc123");
        assert_eq!(
            cases[0].expected.tests,
            Some(TestCounts {
                passed: 4,
                failed: 1
            })
        );
        assert_eq!(cases[1].variant, Variant::Terse);
        assert_eq!(cases[1].expected.tests, None);

        let store = Store::open_in_memory().unwrap();
        let now = Utc::now();
        store
            .insert_session(&SessionRow {
                id: "sess-1".into(),
                kind: SessionKind::Orchestrator,
                client: "test".into(),
                cwd: None,
                account: None,
                pid: None,
                started_at: now,
                ended_at: None,
                status: "active".into(),
            })
            .unwrap();
        let make_run = |id: &str| RunRow {
            id: id.into(),
            session_id: "sess-1".into(),
            parent_run_id: None,
            depth: 0,
            name: None,
            agent: None,
            choice_id: None,
            harness: Harness::Codex,
            account: None,
            model: None,
            effort: None,
            cwd: None,
            worktree_path: None,
            branch: None,
            native_session_id: None,
            state: RunState::Succeeded,
            review: false,
            output_schema: None,
            result_json: None,
            checkpoints_json: None,
            report_json: None,
            error_kind: None,
            prompt: Some("p".into()),
            created_at: now,
            started_at: None,
            finished_at: None,
            isolation: Isolation::None,
            max_turns: None,
            worktree_base: None,
            worktree_repo: None,
            timeout_ms: None,
        };
        store.insert_run(&make_run("abc123-9999-0000")).unwrap();
        store.insert_run(&make_run("def456-full-id")).unwrap();

        let resolved1 = resolve_run(&store, &cases[0].run_id).unwrap();
        assert_eq!(resolved1.id, "abc123-9999-0000");
        let resolved2 = resolve_run(&store, &cases[1].run_id).unwrap();
        assert_eq!(resolved2.id, "def456-full-id");
    }

    #[test]
    fn parse_args_final_text_and_usage_output_tokens() {
        let (c, db) = parse_args(["cases.json".into()]).unwrap();
        assert_eq!(c, "cases.json");
        assert_eq!(db, DEFAULT_DB_PATH);

        let (c, db) = parse_args(["--db".into(), "/tmp/s.db".into(), "cases.json".into()]).unwrap();
        assert_eq!(c, "cases.json");
        assert_eq!(db, "/tmp/s.db");

        let (c, db) = parse_args(["cases.json".into(), "--db=/tmp/x.db".into()]).unwrap();
        assert_eq!(c, "cases.json");
        assert_eq!(db, "/tmp/x.db");

        assert!(parse_args(std::iter::empty::<String>()).is_err());

        assert_eq!(final_text(None), "");
        assert_eq!(final_text(Some("null")), "");
        assert_eq!(final_text(Some("\"hello world\"")), "hello world");
        assert_eq!(
            final_text(Some("{\"status\":\"done\"}")),
            "{\"status\":\"done\"}"
        );

        let store = Store::open_in_memory().unwrap();
        let now = Utc::now();
        store
            .insert_session(&SessionRow {
                id: "s1".into(),
                kind: SessionKind::Orchestrator,
                client: "test".into(),
                cwd: None,
                account: None,
                pid: None,
                started_at: now,
                ended_at: None,
                status: "active".into(),
            })
            .unwrap();
        store
            .insert_run(&RunRow {
                id: "r1".into(),
                session_id: "s1".into(),
                parent_run_id: None,
                depth: 0,
                name: None,
                agent: None,
                choice_id: None,
                harness: Harness::Claude,
                account: None,
                model: None,
                effort: None,
                cwd: None,
                worktree_path: None,
                branch: None,
                native_session_id: None,
                state: RunState::Succeeded,
                review: false,
                output_schema: None,
                result_json: None,
                checkpoints_json: None,
                report_json: None,
                error_kind: None,
                prompt: None,
                created_at: now,
                started_at: None,
                finished_at: None,
                isolation: Isolation::None,
                max_turns: None,
                worktree_base: None,
                worktree_repo: None,
                timeout_ms: None,
            })
            .unwrap();
        assert_eq!(usage_output_tokens(&store, "r1").unwrap(), None);
        store
            .append_event(&so_core::Event {
                id: "e1".into(),
                session_id: "s1".into(),
                run_id: Some("r1".into()),
                ts: now,
                event_type: EventType::Usage,
                data: serde_json::json!({"input_tokens": 10, "output_tokens": 42}),
            })
            .unwrap();
        store
            .append_event(&so_core::Event {
                id: "e2".into(),
                session_id: "s1".into(),
                run_id: Some("r1".into()),
                ts: now,
                event_type: EventType::Usage,
                data: serde_json::json!({"input_tokens": 5, "output_tokens": 8}),
            })
            .unwrap();
        assert_eq!(usage_output_tokens(&store, "r1").unwrap(), Some(50));
    }
}
