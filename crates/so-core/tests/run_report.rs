#![allow(clippy::unwrap_used)]

use serde_json::json;
use so_core::{
    Checkpoint, ReportSource, ReportStatus, RunReport, TestCounts, validate_checkpoints,
};

#[test]
fn accepts_reports_from_values_and_fenced_text_and_stamps_source() {
    let value = json!({
        "status": "done",
        "checkpoints": [{"id": "lint", "met": true, "evidence": "clippy passed", "extra": 1}],
        "blockers": [],
        "pr_url": "https://example.com/pr/1",
        "tests": {"passed": 2, "failed": 0, "extra": true},
        "changed_files": ["src/lib.rs"],
        "next": "merge",
        "notes": "ready",
        "source": "gate",
        "extra": true
    });
    let report = RunReport::from_value(&value).unwrap();
    assert_eq!(report.status, ReportStatus::Done);
    assert_eq!(report.source, ReportSource::Child);
    assert_eq!(report.checkpoints[0].id, "lint");
    assert!(report.checkpoints[0].met);
    assert_eq!(report.checkpoints[0].evidence, "clippy passed");
    assert_eq!(report.pr_url.as_deref(), Some("https://example.com/pr/1"));
    assert_eq!(
        report.tests,
        Some(TestCounts {
            passed: 2,
            failed: 0
        })
    );
    assert_eq!(report.changed_files, ["src/lib.rs"]);
    assert_eq!(report.next.as_deref(), Some("merge"));
    assert_eq!(report.notes.as_deref(), Some("ready"));
    assert_eq!(
        RunReport::from_text(&format!("```json\n{value}\n```")),
        Some(report)
    );
}

#[test]
fn defaults_omitted_fields_and_round_trips_a_gate_report() {
    let report = RunReport::from_value(&json!({"status": "partial"})).unwrap();
    assert_eq!(report.status, ReportStatus::Partial);
    assert!(report.blockers.is_empty());
    assert!(report.checkpoints.is_empty());
    assert!(report.changed_files.is_empty());
    assert_eq!(report.pr_url, None);
    assert_eq!(report.tests, None);
    assert_eq!(report.next, None);
    assert_eq!(report.notes, None);

    let gate = RunReport::blocked(vec!["lint failed".into()], ReportSource::Gate);
    assert_eq!(
        gate,
        RunReport {
            status: ReportStatus::Blocked,
            blockers: vec!["lint failed".into()],
            source: ReportSource::Gate,
            ..report
        }
    );
    let value = serde_json::to_value(&gate).unwrap();
    assert_eq!(value["source"], "gate");
    assert_eq!(value["status"], "blocked");
    assert_eq!(serde_json::from_value::<RunReport>(value).unwrap(), gate);
}

#[test]
fn treats_null_arrays_as_empty_and_missing_checkpoint_evidence_as_empty_string() {
    let report = RunReport::from_value(&json!({
        "status": "done",
        "checkpoints": null,
        "blockers": null,
        "changed_files": null
    }))
    .unwrap();
    assert!(report.checkpoints.is_empty());
    assert!(report.blockers.is_empty());
    assert!(report.changed_files.is_empty());

    let cp_report = RunReport::from_value(&json!({
        "status": "done",
        "checkpoints": [{"id": "lint", "met": true}]
    }))
    .unwrap();
    assert_eq!(cp_report.checkpoints.len(), 1);
    assert_eq!(cp_report.checkpoints[0].id, "lint");
    assert!(cp_report.checkpoints[0].met);
    assert_eq!(cp_report.checkpoints[0].evidence, "");
}

#[test]
fn rejects_missing_unknown_and_invalid_statuses_and_wrong_types() {
    for value in [
        json!(["done"]),
        json!({}),
        json!({"status": "unknown"}),
        json!({"status": "finished"}),
        json!({"status": "Done"}),
        json!({"status": false}),
        json!({"status": "done", "checkpoints": [["lint", true, "passed"]]}),
        json!({"status": "done", "checkpoints": [{"id": "lint", "met": "true", "evidence": ""}]}),
        json!({"status": "done", "checkpoints": [{"id": "lint", "met": true, "evidence": 12}]}),
        json!({"status": "done", "checkpoints": [{"id": "lint", "met": true, "evidence": null}]}),
        json!({"status": "done", "blockers": [false]}),
        json!({"status": "done", "pr_url": []}),
        json!({"status": "done", "tests": [1, 0]}),
        json!({"status": "done", "tests": {"passed": -1, "failed": 0}}),
        json!({"status": "done", "tests": {"passed": 1.5, "failed": 0}}),
        json!({"status": "done", "tests": {"passed": 0}}),
        json!({"status": "done", "changed_files": [1]}),
        json!({"status": "done", "next": true}),
        json!({"status": "done", "notes": 1}),
    ] {
        assert!(RunReport::from_value(&value).is_none(), "{value}");
    }
    assert!(RunReport::from_text("done").is_none());
}

#[test]
fn limits_notes_and_evidence_by_characters() {
    let evidence = "é".repeat(200);
    let notes = "🦀".repeat(500);
    let value = |evidence: &str, notes: &str| {
        json!({
            "status": "failed",
            "checkpoints": [{"id": "lint", "met": false, "evidence": evidence}],
            "notes": notes
        })
    };
    let at_limit = RunReport::from_value(&value(&evidence, &notes)).unwrap();
    assert_eq!(at_limit.checkpoints[0].evidence, evidence);
    assert_eq!(at_limit.notes.as_deref(), Some(notes.as_str()));
    let over_limit = RunReport::from_value(&value(&"é".repeat(201), &"🦀".repeat(501))).unwrap();
    assert_eq!(
        over_limit.checkpoints[0].evidence,
        format!("{}…", "é".repeat(199))
    );
    assert_eq!(over_limit.notes.unwrap(), format!("{}…", "🦀".repeat(499)));
}

#[test]
fn validates_checkpoint_counts_ids_and_text() {
    let checkpoint = |id: &str, text: &str| Checkpoint {
        id: id.into(),
        text: text.into(),
    };
    assert!(validate_checkpoints(&[checkpoint("lint_1.OK-fmt", "ship")]).is_ok());
    let max: Vec<_> = (0..20)
        .map(|id| checkpoint(&format!("{id:040}"), &"🦀".repeat(500)))
        .collect();
    assert!(validate_checkpoints(&max).is_ok());
    let mut over = max;
    over.push(checkpoint("extra", "ship"));
    assert!(validate_checkpoints(&over).is_err());

    for invalid in [
        vec![],
        vec![checkpoint("", "ship")],
        vec![checkpoint("bad id", "ship")],
        vec![checkpoint("é", "ship")],
        vec![checkpoint(&"x".repeat(41), "ship")],
        vec![checkpoint("lint", "")],
        vec![checkpoint("lint", &"🦀".repeat(501))],
        vec![checkpoint("dup", "lint"), checkpoint("dup", "format")],
    ] {
        assert!(validate_checkpoints(&invalid).is_err(), "{invalid:?}");
    }
}
