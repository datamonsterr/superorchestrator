//! Pure rules-based extraction of CI failure logs and unresolved PR review threads (SPEC 7.5).

use serde_json::{Value, json};

/// GraphQL query for `gh api graphql`, extending `THREADS_QUERY` in `review.rs` with per-thread
/// file path, line, and first comment author/body.
pub(crate) const THREADS_QUERY_DETAILED: &str = "query($owner:String!,$name:String!,$number:Int!){repository(owner:$owner,name:$name){pullRequest(number:$number){reviewDecision reviewThreads(first:100){pageInfo{hasNextPage} nodes{isResolved path line comments(first:1){nodes{author{login} body}}}}}}}";

const MAX_LOCATIONS: usize = 5;
const MAX_FAILING_TESTS: usize = 10;
const MAX_THREADS: usize = 5;
const MAX_THREAD_LINE_CHARS: usize = 160;
const TAIL_MAX_LINES: usize = 20;

/// Structured summary extracted from a failed CI job log.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct FailureSummary {
    pub workflow: Option<String>,
    pub job: String,
    pub step: String,
    pub first_error: Option<String>,
    /// File locations (`file:line[:col]`), deduped, at most 5.
    pub locations: Vec<String>,
    /// Failing test names, deduped, at most 10.
    pub failing_tests: Vec<String>,
    fallback: Option<String>,
}

impl FailureSummary {
    /// True when a concrete error rule matched (not just an exit-code fallback).
    pub(crate) fn is_confident(&self) -> bool {
        self.first_error.is_some()
    }

    /// Renders a compact single-line summary capped at `cap` characters (char-boundary safe).
    pub(crate) fn render(&self, cap: usize) -> String {
        if cap == 0 {
            return String::new();
        }
        let mut header_parts = Vec::new();
        if let Some(wf) = self.workflow.as_deref().filter(|s| !s.is_empty()) {
            header_parts.push(wf);
        }
        if !self.job.is_empty() {
            header_parts.push(self.job.as_str());
        }
        if !self.step.is_empty() {
            header_parts.push(self.step.as_str());
        }
        let header = header_parts.join(" / ");
        let reason = self
            .first_error
            .as_deref()
            .or(self.fallback.as_deref())
            .unwrap_or("failed");

        let mut out = if header.is_empty() {
            reason.to_string()
        } else {
            format!("{header}: {reason}")
        };
        if !self.locations.is_empty() {
            out.push_str(" at ");
            out.push_str(&self.locations.join(", "));
        }
        if !self.failing_tests.is_empty() {
            out.push_str("; failing tests: ");
            out.push_str(&self.failing_tests.join(", "));
        }
        truncate_chars(&out, cap)
    }
}

/// Extracts a [`FailureSummary`] from `gh run view --job <id> --log-failed` output.
pub(crate) fn extract(log: &str, workflow: Option<&str>) -> FailureSummary {
    let mut summary = FailureSummary {
        workflow: workflow.map(str::to_string),
        ..Default::default()
    };
    let mut current_group_step: Option<String> = None;
    let mut last_step = String::new();
    let mut error_job: Option<String> = None;
    let mut error_step: Option<String> = None;
    let mut pending_rust_warning: Option<String> = None;
    let mut rust_generic_error: Option<String> = None;
    let mut last_eslint_file: Option<String> = None;

    for raw_line in log.lines() {
        let (job, raw_step, text) = parse_log_line(raw_line);
        if summary.job.is_empty() && !job.is_empty() {
            summary.job = job.to_string();
        }
        if let Some(cmd) = text.strip_prefix("##[group]Run ") {
            let trimmed = cmd.trim();
            if !trimmed.is_empty() {
                current_group_step = Some(trimmed.to_string());
            }
        }
        let step = if !raw_step.is_empty() && raw_step != "UNKNOWN STEP" {
            raw_step.to_string()
        } else {
            current_group_step.clone().unwrap_or_default()
        };
        if !step.is_empty() {
            last_step.clone_from(&step);
        }

        let trimmed = text.trim();
        if trimmed.is_empty() || is_group_noise(trimmed) {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("##[error]") {
            let msg = rest.trim();
            if msg.starts_with("Process completed with exit code ") {
                if summary.fallback.is_none() {
                    summary.fallback = Some(msg.to_string());
                }
                if error_step.is_none() && !step.is_empty() {
                    error_step = Some(step.clone());
                }
                if error_job.is_none() && !job.is_empty() {
                    error_job = Some(job.to_string());
                }
                continue;
            }
        }

        let prev_err = summary.first_error.is_some();
        let prev_tests = summary.failing_tests.len();

        apply_rust_rules(
            trimmed,
            &mut summary,
            &mut pending_rust_warning,
            &mut rust_generic_error,
        );
        apply_node_rules(trimmed, &mut summary, &mut last_eslint_file);
        apply_python_rules(trimmed, &mut summary);
        apply_go_rules(trimmed, &mut summary);

        let matched = (!prev_err && summary.first_error.is_some())
            || summary.failing_tests.len() > prev_tests;
        if matched {
            if error_step.is_none() && !step.is_empty() {
                error_step = Some(step);
            }
            if error_job.is_none() && !job.is_empty() {
                error_job = Some(job.to_string());
            }
        }
    }

    if summary.first_error.is_none() {
        summary.first_error = rust_generic_error;
    }
    if let Some(j) = error_job {
        summary.job = j;
    }
    summary.step = error_step.unwrap_or(last_step);
    summary
}

/// Strips ISO timestamps and ANSI escape sequences from raw `--log-failed` output.
pub(crate) fn clean_log(log: &str) -> String {
    let mut out = String::with_capacity(log.len());
    for raw_line in log.lines() {
        let (job, step, text) = parse_log_line(raw_line);
        if !out.is_empty() {
            out.push('\n');
        }
        if !job.is_empty() && !step.is_empty() {
            out.push_str(job);
            out.push('\t');
            out.push_str(step);
            out.push('\t');
        }
        out.push_str(&text);
    }
    out
}

/// Fail-open summary: cleaned last lines of `log` within `cap` chars.
pub(crate) fn tail_summary(log: &str, cap: usize) -> String {
    if cap == 0 {
        return String::new();
    }
    let mut lines: Vec<String> = Vec::new();
    for raw_line in log.lines() {
        let (_, _, text) = parse_log_line(raw_line);
        let trimmed = text.trim();
        if trimmed.is_empty() || is_group_noise(trimmed) {
            continue;
        }
        if trimmed.starts_with("##[error]Process completed with exit code ") {
            continue;
        }
        lines.push(trimmed.to_string());
    }
    let start = lines.len().saturating_sub(TAIL_MAX_LINES);
    let joined = lines[start..].join("\n");
    truncate_tail_chars(&joined, cap)
}

/// Formats unresolved PR review threads from a `THREADS_QUERY_DETAILED` GraphQL response.
pub(crate) fn threads_summary(json: &str) -> Result<String, String> {
    let v: Value = serde_json::from_str(json).map_err(|_| "gh api gave no JSON")?;
    let pr = &v["data"]["repository"]["pullRequest"];
    if pr.is_null() {
        return Err("gh api returned no pull request".into());
    }
    if pr["reviewThreads"]["pageInfo"]["hasNextPage"] == json!(true) {
        return Err("more than 100 review threads; cannot verify them all".into());
    }
    let nodes = pr["reviewThreads"]["nodes"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let unresolved: Vec<&Value> = nodes
        .iter()
        .filter(|t| t["isResolved"] != json!(true))
        .collect();

    let mut out = Vec::new();
    for t in unresolved.iter().take(MAX_THREADS) {
        let path = t["path"].as_str().unwrap_or("?");
        let loc = match t["line"].as_u64() {
            Some(line) => format!("{path}:{line}"),
            None => path.to_string(),
        };
        let first_comment = t["comments"]["nodes"].as_array().and_then(|a| a.first());
        let author = first_comment
            .and_then(|c| c["author"]["login"].as_str())
            .unwrap_or("unknown");
        let body = first_comment
            .and_then(|c| c["body"].as_str())
            .unwrap_or("")
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("");
        let line = format!("{loc} @{author}: {body}");
        out.push(truncate_chars(&line, MAX_THREAD_LINE_CHARS));
    }
    if unresolved.len() > MAX_THREADS {
        out.push(format!("(+{} more)", unresolved.len() - MAX_THREADS));
    }
    if pr["reviewDecision"].as_str() == Some("CHANGES_REQUESTED") {
        out.push("changes requested".to_string());
    }
    Ok(out.join("\n"))
}

// ---------------------------------------------------------------------------
// Language rules
// ---------------------------------------------------------------------------

fn apply_rust_rules(
    line: &str,
    summary: &mut FailureSummary,
    pending_warning: &mut Option<String>,
    generic_error: &mut Option<String>,
) {
    if let Some(loc) = line.strip_prefix("--> ") {
        let loc = loc.trim();
        if looks_like_file_loc(loc) {
            push_unique(&mut summary.locations, loc.to_string(), MAX_LOCATIONS);
        }
        return;
    }

    if let Some(rest) = line.strip_prefix("test ")
        && let Some(name) = rest.strip_suffix(" ... FAILED")
    {
        push_unique(
            &mut summary.failing_tests,
            name.trim().to_string(),
            MAX_FAILING_TESTS,
        );
        return;
    }

    if let Some(rest) = line.strip_prefix("---- ")
        && let Some(name) = rest.strip_suffix(" stdout ----")
    {
        push_unique(
            &mut summary.failing_tests,
            name.trim().to_string(),
            MAX_FAILING_TESTS,
        );
        return;
    }

    if let Some(idx) = line.find("panicked at ") {
        let panic_msg = line[idx..].trim_end_matches(':').trim();
        set_first_error(&mut summary.first_error, panic_msg);
        let after = &line[idx + "panicked at ".len()..];
        let loc_token = after
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_end_matches(':');
        if looks_like_file_loc(loc_token) {
            push_unique(&mut summary.locations, loc_token.to_string(), MAX_LOCATIONS);
        }
        return;
    }

    if is_rustc_error_line(line) {
        if line.starts_with("error: could not compile ")
            || line.starts_with("error: aborting due to ")
        {
            if summary.first_error.is_none()
                && let Some(warn) = pending_warning.take()
            {
                summary.first_error = Some(warn);
            } else if generic_error.is_none() {
                *generic_error = Some(line.to_string());
            }
        } else if line.starts_with("error: test failed") {
            if generic_error.is_none() {
                *generic_error = Some(line.to_string());
            }
        } else {
            set_first_error(&mut summary.first_error, line);
        }
        return;
    }

    if line.starts_with("warning: ")
        && !line.contains("generated ")
        && !line.starts_with("warning: build failed")
        && pending_warning.is_none()
    {
        *pending_warning = Some(line.to_string());
    }
}

fn is_rustc_error_line(line: &str) -> bool {
    if line.starts_with("error: ") {
        return true;
    }
    if let Some(rest) = line.strip_prefix("error[E")
        && let Some(end) = rest.find("]: ")
    {
        return !rest[..end].is_empty() && rest[..end].chars().all(|c| c.is_ascii_alphanumeric());
    }
    false
}

fn apply_node_rules(
    line: &str,
    summary: &mut FailureSummary,
    last_eslint_file: &mut Option<String>,
) {
    // tsc: `path/file.ts(42,15): error TS2345: ...`
    if let Some((loc, true)) = parse_tsc_paren_loc(line) {
        push_unique(&mut summary.locations, loc, MAX_LOCATIONS);
        set_first_error(&mut summary.first_error, line);
        return;
    }
    // tsc pretty: `path/file.ts:42:15 - error TS2345: ...`
    if let Some(idx) = line.find(" - error TS") {
        let loc = line[..idx].trim();
        if looks_like_file_loc(loc) {
            push_unique(&mut summary.locations, loc.to_string(), MAX_LOCATIONS);
            set_first_error(&mut summary.first_error, line);
            return;
        }
    }

    // eslint file header followed by `line:col  error  msg`
    if let Some(loc) = parse_eslint_error_line(line) {
        if let Some(file) = last_eslint_file.as_deref() {
            push_unique(
                &mut summary.locations,
                format!("{file}:{loc}"),
                MAX_LOCATIONS,
            );
        }
        set_first_error(&mut summary.first_error, line);
        return;
    }
    if looks_like_js_file_header(line) {
        *last_eslint_file = Some(line.to_string());
        return;
    }

    // vitest/jest test name: `× test name 120ms` or `✕ test name`
    if let Some(rest) = line.strip_prefix("× ").or_else(|| line.strip_prefix("✕ ")) {
        let name = strip_trailing_ms(rest.trim());
        if !name.is_empty() {
            push_unique(
                &mut summary.failing_tests,
                name.to_string(),
                MAX_FAILING_TESTS,
            );
        }
        return;
    }

    // vitest location pointer: `❯ src/foo.test.tsx:88:23`
    if let Some(rest) = line.strip_prefix("❯ ") {
        let candidate = rest.split_whitespace().next().unwrap_or("");
        if looks_like_file_loc(candidate) {
            push_unique(&mut summary.locations, candidate.to_string(), MAX_LOCATIONS);
            return;
        }
    }

    if line.starts_with("AssertionError:") {
        set_first_error(&mut summary.first_error, line);
        return;
    }

    // Generic `FAIL ...` (e.g. size-budget `FAIL largest chunk ...` or jest/vitest `FAIL path`)
    if let Some(rest) = line.strip_prefix("FAIL ") {
        let rest = rest.trim();
        if let Some((_, test_name)) = rest.split_once(" > ") {
            push_unique(
                &mut summary.failing_tests,
                test_name.trim().to_string(),
                MAX_FAILING_TESTS,
            );
        } else if looks_like_js_file_header(rest) {
            push_unique(
                &mut summary.failing_tests,
                rest.to_string(),
                MAX_FAILING_TESTS,
            );
        } else {
            set_first_error(&mut summary.first_error, line);
        }
    }
}

fn apply_python_rules(line: &str, summary: &mut FailureSummary) {
    // pytest: `FAILED tests/test_foo.py::test_bar - AssertionError: ...`
    if let Some(rest) = line.strip_prefix("FAILED ") {
        let (test_id, err) = match rest.split_once(" - ") {
            Some((t, e)) => (t.trim(), Some(e.trim())),
            None => (rest.trim(), None),
        };
        if !test_id.is_empty() {
            push_unique(
                &mut summary.failing_tests,
                test_id.to_string(),
                MAX_FAILING_TESTS,
            );
        }
        if let Some(e) = err {
            set_first_error(&mut summary.first_error, e);
        }
        return;
    }

    // pytest assertion line: `E   ...`
    if line.starts_with("E   ") {
        set_first_error(&mut summary.first_error, line);
        return;
    }

    // ruff / mypy: `file.py:line:col: msg`
    if let Some((loc, is_py)) = parse_colon_file_loc(line)
        && is_py
    {
        push_unique(&mut summary.locations, loc, MAX_LOCATIONS);
        // Only treat `file.py:line:col: msg` as first_error when it has a column (ruff/mypy)
        // rather than pytest traceback `file.py:47: in test_fn`.
        if loc_has_col(line) {
            set_first_error(&mut summary.first_error, line);
        }
    }
}

fn apply_go_rules(line: &str, summary: &mut FailureSummary) {
    if let Some(rest) = line.strip_prefix("--- FAIL: ") {
        let name = rest.split_whitespace().next().unwrap_or("").trim();
        if !name.is_empty() {
            push_unique(
                &mut summary.failing_tests,
                name.to_string(),
                MAX_FAILING_TESTS,
            );
        }
        set_first_error(&mut summary.first_error, line);
        return;
    }

    // `router_test.go:54: msg` or `./main.go:10:2: msg`
    if let Some(loc) = parse_go_loc(line) {
        push_unique(&mut summary.locations, loc, MAX_LOCATIONS);
        set_first_error(&mut summary.first_error, line);
    }
}

// ---------------------------------------------------------------------------
// Parsing & formatting helpers
// ---------------------------------------------------------------------------

fn parse_log_line(raw: &str) -> (&str, &str, String) {
    let mut parts = raw.splitn(3, '\t');
    let (job, step, rest) = match (parts.next(), parts.next(), parts.next()) {
        (Some(j), Some(s), Some(r)) => (j, s, r),
        _ => ("", "", raw),
    };
    let rest = rest.strip_prefix('\u{feff}').unwrap_or(rest);
    let without_ts = strip_iso_timestamp(rest);
    (job, step, strip_ansi(without_ts))
}

fn strip_iso_timestamp(s: &str) -> &str {
    let b = s.as_bytes();
    let looks_like_iso = b.len() >= 20
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && b[10] == b'T';
    if !looks_like_iso {
        return s;
    }
    match s.find(' ') {
        Some(idx) => &s[idx + 1..],
        None => "",
    }
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            continue;
        }
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for ch in chars.by_ref() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(ch) = chars.next() {
                        if ch == '\x07' || (ch == '\x1b' && chars.peek() == Some(&'\\')) {
                            if ch == '\x1b' {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
            continue;
        }
        out.push(c);
    }
    out
}

fn is_group_noise(trimmed: &str) -> bool {
    trimmed.starts_with("##[group]")
        || trimmed == "##[endgroup]"
        || trimmed.starts_with("##[command]")
        || trimmed.starts_with("##[debug]")
}

fn set_first_error(slot: &mut Option<String>, msg: &str) {
    if slot.is_none() && !msg.is_empty() {
        *slot = Some(msg.to_string());
    }
}

fn push_unique(vec: &mut Vec<String>, item: String, max: usize) {
    if vec.len() < max && !item.is_empty() && !vec.contains(&item) {
        vec.push(item);
    }
}

fn looks_like_file_loc(s: &str) -> bool {
    let mut parts = s.rsplitn(3, ':');
    let Some(last) = parts.next() else {
        return false;
    };
    let Some(mid) = parts.next() else {
        return false;
    };
    let is_digits = |v: &str| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit());
    if !is_digits(last) {
        return false;
    }
    match parts.next() {
        Some(file) => is_digits(mid) && !file.is_empty() && !file.contains(' '),
        None => !mid.is_empty() && !mid.contains(' ') && mid.contains('.'),
    }
}

fn parse_tsc_paren_loc(line: &str) -> Option<(String, bool)> {
    let paren = line.find('(')?;
    let close = line[paren + 1..].find("): error TS")? + paren + 1;
    let file = line[..paren].trim();
    let coords = &line[paren + 1..close];
    let (l, c) = coords.split_once(',')?;
    if !file.is_empty()
        && !file.contains(' ')
        && !l.is_empty()
        && l.chars().all(|ch| ch.is_ascii_digit())
        && !c.is_empty()
        && c.chars().all(|ch| ch.is_ascii_digit())
    {
        Some((format!("{file}:{l}:{c}"), true))
    } else {
        None
    }
}

fn parse_eslint_error_line(line: &str) -> Option<String> {
    let mut parts = line.split_whitespace();
    let coords = parts.next()?;
    let level = parts.next()?;
    if level != "error" {
        return None;
    }
    let (l, c) = coords.split_once(':')?;
    if !l.is_empty()
        && l.chars().all(|ch| ch.is_ascii_digit())
        && !c.is_empty()
        && c.chars().all(|ch| ch.is_ascii_digit())
    {
        Some(coords.to_string())
    } else {
        None
    }
}

fn looks_like_js_file_header(line: &str) -> bool {
    if line.is_empty() || line.contains(' ') {
        return false;
    }
    [
        ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".vue", ".svelte",
    ]
    .iter()
    .any(|ext| line.ends_with(ext))
}

fn strip_trailing_ms(s: &str) -> &str {
    if let Some(idx) = s.rfind(' ') {
        let tail = &s[idx + 1..];
        if let Some(num) = tail.strip_suffix("ms")
            && !num.is_empty()
            && num.chars().all(|c| c.is_ascii_digit())
        {
            return s[..idx].trim_end();
        }
    }
    s
}

fn parse_colon_file_loc(line: &str) -> Option<(String, bool)> {
    let mut parts = line.splitn(4, ':');
    let file = parts.next()?;
    let line_no = parts.next()?;
    if file.contains(' ') || !(file.ends_with(".py") || file.ends_with(".pyi")) {
        return None;
    }
    if line_no.is_empty() || !line_no.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    if let Some(col) = parts.next()
        && !col.is_empty()
        && col.chars().all(|c| c.is_ascii_digit())
        && parts.next().is_some()
    {
        return Some((format!("{file}:{line_no}:{col}"), true));
    }
    Some((format!("{file}:{line_no}"), true))
}

fn loc_has_col(line: &str) -> bool {
    let mut parts = line.splitn(4, ':');
    let _file = parts.next();
    let _line_no = parts.next();
    matches!(parts.next(), Some(col) if !col.is_empty() && col.chars().all(|c| c.is_ascii_digit()))
        && parts.next().is_some()
}

fn parse_go_loc(line: &str) -> Option<String> {
    let mut parts = line.splitn(4, ':');
    let file = parts.next()?;
    let line_no = parts.next()?;
    if file.contains(' ') || !file.ends_with(".go") {
        return None;
    }
    if line_no.is_empty() || !line_no.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    if let Some(col) = parts.next()
        && !col.is_empty()
        && col.chars().all(|c| c.is_ascii_digit())
        && parts.next().is_some()
    {
        return Some(format!("{file}:{line_no}:{col}"));
    }
    Some(format!("{file}:{line_no}"))
}

pub(crate) fn truncate_chars(s: &str, cap: usize) -> String {
    if cap == 0 {
        return String::new();
    }
    if s.chars().count() <= cap {
        return s.to_string();
    }
    if cap == 1 {
        return "…".to_string();
    }
    let mut out: String = s.chars().take(cap - 1).collect();
    out.push('…');
    out
}

fn truncate_tail_chars(s: &str, cap: usize) -> String {
    if cap == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= cap {
        return s.to_string();
    }
    if cap == 1 {
        return "…".to_string();
    }
    let tail: String = s.chars().skip(count - (cap - 1)).collect();
    format!("…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const NODE_WEB_SIZE_REAL: &str = include_str!("../../tests/fixtures/ci/node-web-size-real.log");
    const RUST_COMPILE: &str = include_str!("../../tests/fixtures/ci/rust-compile.log");
    const RUST_TEST: &str = include_str!("../../tests/fixtures/ci/rust-test.log");
    const NODE_TSC: &str = include_str!("../../tests/fixtures/ci/node-tsc.log");
    const NODE_VITEST: &str = include_str!("../../tests/fixtures/ci/node-vitest.log");
    const PYTHON_PYTEST: &str = include_str!("../../tests/fixtures/ci/python-pytest.log");
    const GO_TEST: &str = include_str!("../../tests/fixtures/ci/go-test.log");
    const THREADS_JSON: &str = include_str!("../../tests/fixtures/ci/threads.json");

    #[test]
    fn extracts_real_node_web_size_failure() {
        let s = extract(NODE_WEB_SIZE_REAL, Some("CI"));
        assert_eq!(s.job, "web");
        assert_eq!(s.step, "pnpm -C web size");
        assert_eq!(
            s.first_error.as_deref(),
            Some("FAIL largest chunk (DashboardPage-PiovkvY-.js): 122.2 kB gzip (budget 120)")
        );
        assert!(s.locations.is_empty());
        assert!(s.failing_tests.is_empty());
        assert!(s.is_confident());
        let rendered = s.render(1500);
        assert!(rendered.contains("CI / web / pnpm -C web size"));
        assert!(rendered.contains("FAIL largest chunk"));
    }

    #[test]
    fn extracts_rust_compile_failure() {
        let s = extract(RUST_COMPILE, Some("CI"));
        assert_eq!(s.job, "build");
        assert_eq!(s.step, "cargo clippy --all-targets -- -D warnings");
        assert_eq!(
            s.first_error.as_deref(),
            Some("error[E0308]: mismatched types")
        );
        assert_eq!(
            s.locations,
            vec![
                "crates/so-supervisor/src/runs/review.rs:42:9",
                "crates/so-supervisor/src/runs/pump.rs:118:14",
            ]
        );
        assert!(s.failing_tests.is_empty());
        assert!(s.is_confident());
        let rendered = s.render(1500);
        assert!(rendered.contains("crates/so-supervisor/src/runs/review.rs:42:9"));
    }

    #[test]
    fn extracts_rust_test_failure() {
        let s = extract(RUST_TEST, Some("CI"));
        assert_eq!(s.job, "test");
        assert_eq!(s.step, "Run cargo test --workspace");
        assert!(s.is_confident());
        assert!(
            s.first_error
                .as_deref()
                .is_some_and(|e| e.contains("panicked at") || e.contains("assertion")),
            "unexpected first_error: {:?}",
            s.first_error
        );
        assert_eq!(
            s.locations,
            vec![
                "crates/so-supervisor/src/runs/review.rs:88:9",
                "crates/so-supervisor/src/runs/review.rs:112:5",
            ]
        );
        assert_eq!(
            s.failing_tests,
            vec![
                "runs::review::tests::gate_retries_twice",
                "runs::review::tests::gate_blocks_after_limit",
            ]
        );
    }

    #[test]
    fn extracts_node_tsc_failure() {
        let s = extract(NODE_TSC, Some("Web"));
        assert_eq!(s.job, "typecheck");
        assert_eq!(s.step, "pnpm -C web typecheck");
        assert_eq!(
            s.first_error.as_deref(),
            Some(
                "src/features/timeline/derive.ts(42,15): error TS2345: Argument of type 'string | undefined' is not assignable to parameter of type 'string'."
            )
        );
        assert_eq!(
            s.locations,
            vec![
                "src/features/timeline/derive.ts:42:15",
                "src/features/timeline/TimelinePage.tsx:108:7",
            ]
        );
        assert!(s.failing_tests.is_empty());
        assert!(s.is_confident());
    }

    #[test]
    fn extracts_node_vitest_failure() {
        let s = extract(NODE_VITEST, Some("Web"));
        assert_eq!(s.job, "web-test");
        assert_eq!(s.step, "pnpm -C web test");
        assert_eq!(
            s.first_error.as_deref(),
            Some("AssertionError: expected 'gpt-4' to be 'gpt-5'")
        );
        assert_eq!(
            s.locations,
            vec!["src/features/routing/RoutingPage.test.tsx:88:23"]
        );
        assert_eq!(
            s.failing_tests,
            vec!["Levels tab > adds a model through the dialog"]
        );
        assert!(s.is_confident());
    }

    #[test]
    fn extracts_python_pytest_failure() {
        let s = extract(PYTHON_PYTEST, Some("Python"));
        assert_eq!(s.job, "pytest");
        assert_eq!(s.step, "uv run pytest");
        assert_eq!(
            s.first_error.as_deref(),
            Some("E   AssertionError: assert 'lite' == 'flash'")
        );
        assert_eq!(s.locations, vec!["tests/test_router.py:47"]);
        assert_eq!(
            s.failing_tests,
            vec!["tests/test_router.py::test_routes_fallback_model"]
        );
        assert!(s.is_confident());
    }

    #[test]
    fn extracts_go_test_failure() {
        let s = extract(GO_TEST, Some("Go"));
        assert_eq!(s.job, "go-test");
        assert_eq!(s.step, "go test ./...");
        assert_eq!(
            s.first_error.as_deref(),
            Some("router_test.go:54: expected fallback \"lite\", got \"pro\"")
        );
        assert_eq!(s.locations, vec!["router_test.go:54"]);
        assert_eq!(s.failing_tests, vec!["TestRouterSelect"]);
        assert!(s.is_confident());
    }

    #[test]
    fn handles_eslint_ruff_mypy_and_go_vet() {
        let eslint_log = "\
lint\tUNKNOWN STEP\t2026-12-01T10:00:00Z ##[group]Run pnpm eslint .\n\
lint\tUNKNOWN STEP\t2026-12-01T10:00:01Z /repo/web/src/App.tsx\n\
lint\tUNKNOWN STEP\t2026-12-01T10:00:02Z   14:9  error  'x' is assigned a value but never used  @typescript-eslint/no-unused-vars\n\
lint\tUNKNOWN STEP\t2026-12-01T10:00:03Z ##[error]Process completed with exit code 1.\n";
        let e = extract(eslint_log, None);
        assert!(e.is_confident());
        assert_eq!(e.locations, vec!["/repo/web/src/App.tsx:14:9"]);
        assert!(
            e.first_error
                .as_deref()
                .is_some_and(|m| m.contains("no-unused-vars"))
        );

        let mypy_log = "\
check\tUNKNOWN STEP\t2026-12-01T10:00:00Z ##[group]Run mypy src\n\
check\tUNKNOWN STEP\t2026-12-01T10:00:01Z src/app.py:19:5: error: Incompatible return value type\n";
        let m = extract(mypy_log, None);
        assert!(m.is_confident());
        assert_eq!(m.locations, vec!["src/app.py:19:5"]);
        assert_eq!(
            m.first_error.as_deref(),
            Some("src/app.py:19:5: error: Incompatible return value type")
        );

        let vet_log = "\
vet\tUNKNOWN STEP\t2026-12-01T10:00:00Z ##[group]Run go vet ./...\n\
vet\tUNKNOWN STEP\t2026-12-01T10:00:01Z ./main.go:10:2: fmt.Printf format %d has arg of wrong type string\n";
        let v = extract(vet_log, None);
        assert!(v.is_confident());
        assert_eq!(v.locations, vec!["./main.go:10:2"]);
    }

    #[test]
    fn exit_code_only_is_not_confident_and_uses_fallback() {
        let log = "\
job1\tUNKNOWN STEP\t2026-12-01T10:00:00Z ##[group]Run ./scripts/check.sh\n\
job1\tUNKNOWN STEP\t2026-12-01T10:00:01Z doing something opaque\n\
job1\tUNKNOWN STEP\t2026-12-01T10:00:02Z ##[error]Process completed with exit code 42.\n";
        let s = extract(log, Some("CI"));
        assert!(!s.is_confident());
        assert!(s.first_error.is_none());
        let rendered = s.render(1500);
        assert!(rendered.contains("Process completed with exit code 42."));
    }

    #[test]
    fn render_and_tail_respect_char_cap_with_multibyte_chars() {
        let log = "\
j\tUNKNOWN STEP\t2026-12-01T10:00:00Z ##[group]Run echo\n\
j\tUNKNOWN STEP\t2026-12-01T10:00:01Z \x1b[31merror: naïve café 🚀🔥💥 fails here with a very long message\x1b[0m\n";
        let s = extract(log, Some("CI"));
        for cap in [0, 1, 10, 25, 50] {
            let r = s.render(cap);
            assert!(r.chars().count() <= cap, "render({cap}) exceeded cap: {r}");
            let t = tail_summary(log, cap);
            assert!(t.chars().count() <= cap, "tail({cap}) exceeded cap: {t}");
            assert!(!t.contains('\x1b'));
            assert!(!t.contains("##[group]"));
        }
    }

    #[test]
    fn summarizes_unresolved_threads() {
        let out = threads_summary(THREADS_JSON).expect("valid threads json");
        let lines: Vec<&str> = out.lines().collect();
        assert!(out.contains(
            "crates/so-supervisor/src/runs/review.rs:274 @bob: Handle missing line numbers gracefully."
        ));
        assert!(!out.contains("crates/so-supervisor/src/runs/mod.rs"));
        assert!(!out.contains("Otherwise file-level comments"));
        assert!(out.contains("web/src/features/timeline/derive.ts"));
        assert!(out.contains("(+2 more)"));
        assert!(out.contains("changes requested"));
        for line in &lines {
            if !line.starts_with("(+") && *line != "changes requested" {
                assert!(
                    line.chars().count() <= 160,
                    "thread line exceeded 160 chars ({}): {line}",
                    line.chars().count()
                );
            }
        }
    }

    #[test]
    fn token_size_under_400_and_print_table() {
        let fixtures = [
            ("node-web-size-real.log", NODE_WEB_SIZE_REAL, Some("CI")),
            ("rust-compile.log", RUST_COMPILE, Some("CI")),
            ("rust-test.log", RUST_TEST, Some("CI")),
            ("node-tsc.log", NODE_TSC, Some("Web")),
            ("node-vitest.log", NODE_VITEST, Some("Web")),
            ("python-pytest.log", PYTHON_PYTEST, Some("Python")),
            ("go-test.log", GO_TEST, Some("Go")),
        ];
        println!(
            "\n| Fixture | Raw chars | Raw tokens | Summary chars | Summary tokens | Reduction |"
        );
        println!("| --- | ---: | ---: | ---: | ---: | ---: |");
        for (name, raw, wf) in fixtures {
            let raw_chars = raw.chars().count();
            let raw_tokens = raw_chars.div_ceil(4);
            let summary = extract(raw, wf).render(1500);
            let sum_chars = summary.chars().count();
            let sum_tokens = sum_chars.div_ceil(4);
            assert!(
                sum_tokens <= 400,
                "{name} summary tokens {sum_tokens} > 400: {summary}"
            );
            let pct = 100.0 * (1.0 - (sum_tokens as f64 / raw_tokens.max(1) as f64));
            println!(
                "| {name} | {raw_chars} | {raw_tokens} | {sum_chars} | {sum_tokens} | {pct:.1}% |"
            );
        }
    }
}
