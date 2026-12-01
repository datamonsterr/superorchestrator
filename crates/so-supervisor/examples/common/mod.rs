//! Shared helpers for `so-supervisor` evaluation examples.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use so_core::expand_tilde;
use so_core::report::{ReportSource, ReportStatus};
use so_store::Store;

pub const DEFAULT_DB_PATH: &str = "~/.config/superorchestrator/state.db";
pub const ALL_EVENTS: usize = 1_000_000;

pub type BoxResult<T> = Result<T, Box<dyn std::error::Error>>;

pub enum Tokenizer {
    TiktokenO200k,
    CharsDiv4,
}

impl Tokenizer {
    pub fn detect() -> Self {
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

    pub fn label(&self) -> &'static str {
        match self {
            Self::TiktokenO200k => "tiktoken (o200k_base)",
            Self::CharsDiv4 => "chars/4 (tiktoken unavailable)",
        }
    }

    pub fn count_batch(&self, texts: &[String]) -> BoxResult<Vec<usize>> {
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

pub fn format_status(s: ReportStatus) -> &'static str {
    match s {
        ReportStatus::Done => "done",
        ReportStatus::Blocked => "blocked",
        ReportStatus::Partial => "partial",
        ReportStatus::Failed => "failed",
        ReportStatus::Unknown => "unknown",
    }
}

pub fn format_source(s: ReportSource) -> &'static str {
    match s {
        ReportSource::Child => "child",
        ReportSource::Clairic => "clairic",
        ReportSource::Gate => "gate",
        ReportSource::None => "none",
    }
}

pub fn median_usize(values: &[usize]) -> f64 {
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

#[allow(dead_code)]
pub fn median_f64(values: &[f64]) -> f64 {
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

/// Copies `db_arg` (and any `-wal`/`-shm` sidecars) to a temporary directory,
/// migrates the temporary copy if needed, and opens it read-only.
pub fn open_read_only_copy(db_arg: &str) -> BoxResult<(tempfile::TempDir, Store, PathBuf)> {
    let src_db: PathBuf = expand_tilde(db_arg)?;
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
    // Migrate only the temp copy if the live DB is on an older schema, then reopen read-only.
    drop(Store::open(&copy_db)?);
    let store = Store::open_read_only(&copy_db)?;
    Ok((tmp_dir, store, src_db))
}
