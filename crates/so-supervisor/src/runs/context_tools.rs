//! Context tools (tokimi + OtherSkill) launch preparation and decision logic.

use serde_json::json;
use so_accounts::tooling::{SystemExec, ToolState, ToolStatus, check_account, prepare_account};
use so_core::config::ContextToolsMode;
use so_core::{AccountFile, EventType};
use so_store::RunRow;

use super::RunManager;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ContextToolsOutcome {
    Ready,
    Warn(String),
}

fn is_ready_or_unmanaged(state: &ToolState) -> bool {
    matches!(state, ToolState::Ok | ToolState::Unmanaged)
}

fn status_ready_or_unmanaged(status: &ToolStatus) -> bool {
    is_ready_or_unmanaged(&status.tokimi) && is_ready_or_unmanaged(&status.otherskill)
}

fn only_not_found(status: &ToolStatus) -> bool {
    let tokimi_ok_or_nf =
        is_ready_or_unmanaged(&status.tokimi) || matches!(status.tokimi, ToolState::NotFound(_));
    let os_ok_or_nf = is_ready_or_unmanaged(&status.otherskill)
        || matches!(status.otherskill, ToolState::NotFound(_));
    tokimi_ok_or_nf && os_ok_or_nf
}

fn not_ready_message(account_name: &str, detail: impl std::fmt::Display) -> String {
    format!(
        "context tools not ready for account {account_name}: {detail}; run `superorchestrator doctor`"
    )
}

static PREPARE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn with_prepare_lock<T>(f: impl FnOnce() -> T) -> T {
    let _guard = PREPARE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    f()
}

/// Pure decision helper for context-tool preparation at run launch.
pub(crate) fn ensure_with(
    mode: ContextToolsMode,
    account_name: &str,
    check: impl FnOnce() -> ToolStatus,
    prepare: impl FnOnce() -> Result<ToolStatus, String>,
) -> Result<ContextToolsOutcome, String> {
    if mode == ContextToolsMode::Off {
        return Ok(ContextToolsOutcome::Ready);
    }

    let initial = check();
    if status_ready_or_unmanaged(&initial) {
        return Ok(ContextToolsOutcome::Ready);
    }
    if mode == ContextToolsMode::Auto && only_not_found(&initial) {
        return Ok(ContextToolsOutcome::Ready);
    }

    let after = match prepare() {
        Ok(st) => st,
        Err(e) => {
            let msg = not_ready_message(account_name, e);
            return match mode {
                ContextToolsMode::Require => Err(msg),
                ContextToolsMode::Auto => Ok(ContextToolsOutcome::Warn(msg)),
                ContextToolsMode::Off => Ok(ContextToolsOutcome::Ready),
            };
        }
    };

    if status_ready_or_unmanaged(&after) {
        return Ok(ContextToolsOutcome::Ready);
    }
    if mode == ContextToolsMode::Auto && only_not_found(&after) {
        return Ok(ContextToolsOutcome::Ready);
    }

    let msg = not_ready_message(account_name, after);
    match mode {
        ContextToolsMode::Require => Err(msg),
        ContextToolsMode::Auto => Ok(ContextToolsOutcome::Warn(msg)),
        ContextToolsMode::Off => Ok(ContextToolsOutcome::Ready),
    }
}

impl RunManager {
    /// Ensures tokimi and OtherSkill are configured for `account` per `[context_tools]`.
    pub(crate) async fn ensure_context_tools(
        &self,
        row: &RunRow,
        account: &AccountFile,
    ) -> Result<(), String> {
        let cfg = self.config().context_tools.clone();
        if cfg.mode == ContextToolsMode::Off {
            return Ok(());
        }
        let host = self
            .host()
            .cloned()
            .ok_or_else(|| "the host environment (HOME) is not available".to_string())?;
        let account = account.clone();
        let outcome = self
            .blocking(move || {
                with_prepare_lock(|| {
                    ensure_with(
                        cfg.mode,
                        &account.name,
                        || check_account(&account, &host, &cfg),
                        || {
                            prepare_account(&account, &host, &cfg, &SystemExec)
                                .map_err(|e| e.to_string())
                        },
                    )
                })
            })
            .await
            .map_err(|e| e.message)??;

        if let ContextToolsOutcome::Warn(warning) = outcome {
            tracing::warn!(run_id = %row.id, "{warning}");
            self.emit(
                &row.session_id,
                Some(&row.id),
                EventType::Progress,
                json!({
                    "step": "context tools",
                    "status": "warning",
                    "note": warning,
                }),
            )
            .await;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok_status() -> ToolStatus {
        ToolStatus {
            tokimi: ToolState::Ok,
            otherskill: ToolState::Ok,
        }
    }

    #[test]
    fn context_tools_off_skips_check_and_prepare() {
        let out = ensure_with(
            ContextToolsMode::Off,
            "codex-1",
            || panic!("check should not be called in Off mode"),
            || panic!("prepare should not be called in Off mode"),
        )
        .unwrap();
        assert_eq!(out, ContextToolsOutcome::Ready);
    }

    #[test]
    fn context_tools_ready_skips_prepare() {
        let out = ensure_with(ContextToolsMode::Require, "codex-1", ok_status, || {
            panic!("prepare should not be called when already ready")
        })
        .unwrap();
        assert_eq!(out, ContextToolsOutcome::Ready);

        let out = ensure_with(
            ContextToolsMode::Auto,
            "codex-1",
            || ToolStatus {
                tokimi: ToolState::Unmanaged,
                otherskill: ToolState::Ok,
            },
            || panic!("prepare should not be called when unmanaged/ok"),
        )
        .unwrap();
        assert_eq!(out, ContextToolsOutcome::Ready);
    }

    #[test]
    fn context_tools_require_missing_after_prepare_errors_with_doctor_hint() {
        let err = ensure_with(
            ContextToolsMode::Require,
            "codex-1",
            || ToolStatus {
                tokimi: ToolState::Missing("hook missing".into()),
                otherskill: ToolState::Ok,
            },
            || {
                Ok(ToolStatus {
                    tokimi: ToolState::Missing("hook still missing".into()),
                    otherskill: ToolState::Ok,
                })
            },
        )
        .unwrap_err();
        assert!(
            err.contains("context tools not ready for account codex-1:"),
            "{err}"
        );
        assert!(err.contains("superorchestrator doctor"), "{err}");
    }

    #[test]
    fn context_tools_auto_missing_warns_and_returns_ok() {
        let out = ensure_with(
            ContextToolsMode::Auto,
            "codex-1",
            || ToolStatus {
                tokimi: ToolState::Missing("hook missing".into()),
                otherskill: ToolState::Ok,
            },
            || {
                Ok(ToolStatus {
                    tokimi: ToolState::Missing("hook still missing".into()),
                    otherskill: ToolState::Ok,
                })
            },
        )
        .unwrap();
        match out {
            ContextToolsOutcome::Warn(msg) => {
                assert!(msg.contains("codex-1"), "{msg}");
                assert!(msg.contains("hook still missing"), "{msg}");
            }
            ContextToolsOutcome::Ready => panic!("expected warning"),
        }
    }

    #[test]
    fn context_tools_auto_only_not_found_skips_prepare_and_warns_nothing() {
        let out = ensure_with(
            ContextToolsMode::Auto,
            "codex-1",
            || ToolStatus {
                tokimi: ToolState::NotFound("tokimi_dir unset".into()),
                otherskill: ToolState::Ok,
            },
            || panic!("prepare should not be called when Auto only sees NotFound"),
        )
        .unwrap();
        assert_eq!(out, ContextToolsOutcome::Ready);
    }

    #[test]
    fn with_prepare_lock_serializes_concurrent_callers() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Barrier};
        use std::time::Duration;

        const THREADS: usize = 8;
        let barrier = Arc::new(Barrier::new(THREADS));
        let inside = Arc::new(AtomicUsize::new(0));
        let max_inside = Arc::new(AtomicUsize::new(0));

        let handles: Vec<_> = (0..THREADS)
            .map(|_| {
                let barrier = Arc::clone(&barrier);
                let inside = Arc::clone(&inside);
                let max_inside = Arc::clone(&max_inside);
                std::thread::spawn(move || {
                    barrier.wait();
                    with_prepare_lock(|| {
                        let cur = inside.fetch_add(1, Ordering::SeqCst) + 1;
                        max_inside.fetch_max(cur, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(10));
                        inside.fetch_sub(1, Ordering::SeqCst);
                    });
                })
            })
            .collect();

        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(max_inside.load(Ordering::SeqCst), 1);
    }
}
