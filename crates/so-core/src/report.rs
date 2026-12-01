//! Completion criteria and structured run outcomes.

use std::collections::HashSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Checkpoint {
    pub id: String,
    pub text: String,
}

/// Validates a supplied checkpoint list. Callers handle omission separately.
pub fn validate_checkpoints(checkpoints: &[Checkpoint]) -> Result<(), String> {
    if !(1..=20).contains(&checkpoints.len()) {
        return Err("checkpoints must contain 1 to 20 items".into());
    }
    let mut ids = HashSet::with_capacity(checkpoints.len());
    for (index, checkpoint) in checkpoints.iter().enumerate() {
        let id = checkpoint.id.as_str();
        if id.is_empty()
            || id.len() > 40
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        {
            return Err(format!(
                "checkpoint {} id must contain 1 to 40 characters from [A-Za-z0-9_.-]",
                index + 1
            ));
        }
        if !ids.insert(id) {
            return Err(format!("duplicate checkpoint id: {id}"));
        }
        if checkpoint.text.is_empty() || checkpoint.text.chars().nth(500).is_some() {
            return Err(format!(
                "checkpoint {id} text must contain 1 to 500 characters"
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ReportStatus {
    Done,
    Blocked,
    Partial,
    Failed,
    Unknown,
}

impl std::fmt::Display for ReportStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Partial => "partial",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ReportSource {
    Child,
    Clairic,
    None,
    Gate,
}

impl std::fmt::Display for ReportSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Child => "child",
            Self::Clairic => "clairic",
            Self::None => "none",
            Self::Gate => "gate",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CheckpointResult {
    pub id: String,
    pub met: bool,
    #[serde(default)]
    pub evidence: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TestCounts {
    pub passed: u64,
    pub failed: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunReport {
    pub status: ReportStatus,
    #[serde(default)]
    pub checkpoints: Vec<CheckpointResult>,
    #[serde(default)]
    pub blockers: Vec<String>,
    pub pr_url: Option<String>,
    pub tests: Option<TestCounts>,
    #[serde(default)]
    pub changed_files: Vec<String>,
    pub next: Option<String>,
    pub notes: Option<String>,
    pub source: ReportSource,
}

impl RunReport {
    pub fn blocked(blockers: Vec<String>, source: ReportSource) -> Self {
        Self {
            status: ReportStatus::Blocked,
            checkpoints: Vec::new(),
            blockers,
            pr_url: None,
            tests: None,
            changed_files: Vec::new(),
            next: None,
            notes: None,
            source,
        }
    }

    /// Parses an agent's structured result and assigns its source.
    pub fn from_value(value: &Value) -> Option<Self> {
        let fields = value.as_object()?;
        // Serde's struct visitor also accepts positional arrays. The report uses objects.
        if fields
            .get("tests")
            .is_some_and(|counts| !counts.is_null() && !counts.is_object())
            || fields
                .get("checkpoints")
                .and_then(Value::as_array)
                .is_some_and(|list| list.iter().any(|entry| !entry.is_object()))
        {
            return None;
        }
        let mut fields = fields.clone();
        for key in ["checkpoints", "blockers", "changed_files"] {
            if fields.get(key).is_some_and(Value::is_null) {
                fields.remove(key);
            }
        }
        fields.insert("source".into(), Value::String("child".into()));
        let mut report: Self = serde_json::from_value(Value::Object(fields)).ok()?;
        if report.status == ReportStatus::Unknown {
            return None;
        }
        for checkpoint in &mut report.checkpoints {
            truncate(&mut checkpoint.evidence, 200);
        }
        if let Some(notes) = &mut report.notes {
            truncate(notes, 500);
        }
        Some(report)
    }

    /// Parses an agent's final text with the same rules as structured output validation.
    pub fn from_text(text: &str) -> Option<Self> {
        Self::from_value(&parse_json_result(text)?)
    }
}

fn truncate(text: &mut String, limit: usize) {
    let mut chars = text.char_indices().skip(limit - 1);
    if let Some((last, _)) = chars.next()
        && chars.next().is_some()
    {
        text.truncate(last);
        text.push('…');
    }
}

/// A JSON value from a final message, tolerating a Markdown code fence around it.
pub fn parse_json_result(text: &str) -> Option<Value> {
    let t = text.trim();
    let t = t
        .strip_prefix("```json")
        .or_else(|| t.strip_prefix("```"))
        .map_or(t, |rest| rest.trim_end().trim_end_matches("```").trim());
    serde_json::from_str(t).ok()
}
