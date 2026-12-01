//! The system addendum every run gets (SPEC 7.4).

use serde_json::Value;

/// Highest depth a run may have; fixed by SPEC 7.7.
pub const MAX_DEPTH: u8 = 2;

const TERSE_REPORT_INSTRUCTIONS: &str = "\
- Your final message is parsed by a program, not read by a person. Make it one JSON object and nothing else, with no prose and no code fence:\n  \
{\"status\":\"done|blocked|partial|failed\",\"checkpoints\":[{\"id\":\"<id>\",\"met\":true,\"evidence\":\"<under 200 chars>\"}],\"blockers\":[\"<what stops you>\"],\"pr_url\":\"<url>\",\"tests\":{\"passed\":0,\"failed\":0},\"changed_files\":[\"<path>\"],\"next\":\"<next action>\",\"notes\":\"<under 500 chars>\"}\n  \
Only status is required. Leave out empty and unknown fields. Give one checkpoints entry per Definition of done item. Use blocked with blockers when you cannot finish.\n";

pub fn child_instructions(
    run_id: &str,
    depth: u8,
    parent: Option<&str>,
    output_schema: Option<&Value>,
    prose_result: bool,
) -> String {
    let parent = parent.map_or("the orchestrator".to_string(), |p| format!("run {p}"));
    let mut s = format!(
        "You are a subagent run of superorchestrator.\n\
         - Your run id is {run_id}. Your depth is {depth}. Your parent is {parent}.\n\
         - Never wait for a person. Nobody is watching this session.\n\
         - Use the ask_parent tool for decisions and blockers.\n\
         - Call report_progress(step, status) at each step of your work.\n"
    );
    if output_schema.is_some() || prose_result {
        s.push_str("- Finish with a final result.\n");
        if let Some(schema) = output_schema {
            s.push_str(&format!(
                "- Your final result must be a single JSON value that matches this JSON Schema, \
                 with no other text:\n{schema}\n"
            ));
        }
    } else {
        s.push_str(TERSE_REPORT_INSTRUCTIONS);
    }
    if depth < MAX_DEPTH {
        s.push_str("- You may call spawn_agent to delegate parts of your task.\n");
    } else {
        s.push_str(&format!(
            "- You are at the maximum depth ({MAX_DEPTH}); do not call spawn_agent.\n"
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_the_spec_points() {
        let s = child_instructions(
            "r1",
            1,
            Some("p0"),
            Some(&serde_json::json!({"type": "object"})),
            false,
        );
        for want in [
            "r1",
            "depth is 1",
            "run p0",
            "Never wait for a person",
            "ask_parent",
            "report_progress(step, status)",
            "JSON Schema",
            "may call spawn_agent",
        ] {
            assert!(s.contains(want), "missing {want}: {s}");
        }
        let deep = child_instructions("r2", 2, None, None, false);
        assert!(deep.contains("do not call spawn_agent") && !deep.contains("JSON Schema"));
    }

    #[test]
    fn default_uses_terse_report_instructions() {
        let s = child_instructions("r1", 1, None, None, false);
        let expected = "\
- Your final message is parsed by a program, not read by a person. Make it one JSON object and nothing else, with no prose and no code fence:
  {\"status\":\"done|blocked|partial|failed\",\"checkpoints\":[{\"id\":\"<id>\",\"met\":true,\"evidence\":\"<under 200 chars>\"}],\"blockers\":[\"<what stops you>\"],\"pr_url\":\"<url>\",\"tests\":{\"passed\":0,\"failed\":0},\"changed_files\":[\"<path>\"],\"next\":\"<next action>\",\"notes\":\"<under 500 chars>\"}
  Only status is required. Leave out empty and unknown fields. Give one checkpoints entry per Definition of done item. Use blocked with blockers when you cannot finish.";
        assert!(s.contains(expected), "missing exact terse text: {s}");
        assert!(
            !s.contains("Finish with a final result."),
            "unexpected prose line: {s}"
        );
    }

    #[test]
    fn output_schema_keeps_schema_line_without_terse_text() {
        let s = child_instructions(
            "r1",
            1,
            None,
            Some(&serde_json::json!({"type": "object"})),
            false,
        );
        assert!(
            s.contains("Finish with a final result."),
            "missing prose line: {s}"
        );
        assert!(s.contains("JSON Schema"), "missing schema line: {s}");
        assert!(
            !s.contains("parsed by a program"),
            "unexpected terse text: {s}"
        );
    }

    #[test]
    fn prose_result_keeps_old_line_without_terse_text() {
        let s = child_instructions("r1", 1, None, None, true);
        assert!(
            s.contains("- Finish with a final result.\n"),
            "missing prose line: {s}"
        );
        assert!(
            !s.contains("parsed by a program"),
            "unexpected terse text: {s}"
        );
    }
}
