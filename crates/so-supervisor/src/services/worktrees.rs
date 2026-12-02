//! Run worktrees (`worktrees list|prune`, `GET /worktrees`, `POST /worktrees/prune`).

use std::path::{Path, PathBuf};

use chrono::Utc;
use serde_json::json;
use so_core::{Event, EventType, new_id};
use so_store::{RunRow, SessionFilter, Store};

use crate::runs::target_dir;
use crate::runs::worktree::{Created, remove};

const LIMIT: usize = 100_000;

/// Every run that has (or had) a worktree, oldest first.
pub fn runs_with_worktree(store: &Store) -> so_store::Result<Vec<RunRow>> {
    let mut out: Vec<RunRow> = Vec::new();
    for s in store.list_sessions(SessionFilter::All, LIMIT)? {
        out.extend(
            store
                .list_runs_by_session(&s.id, LIMIT)?
                .into_iter()
                .filter(|r| r.worktree_path.is_some()),
        );
    }
    out.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
    Ok(out)
}

/// Whether the worktree directory of `r` still exists.
pub fn exists(r: &RunRow) -> bool {
    r.worktree_path
        .as_deref()
        .is_some_and(|p| Path::new(p).is_dir())
}

/// The worktree of a run, from the run's row.
pub fn created_of(r: &RunRow) -> Option<Created> {
    Some(Created {
        path: PathBuf::from(r.worktree_path.clone()?),
        branch: r.branch.clone()?,
        base: r.worktree_base.clone()?,
        repo: PathBuf::from(r.worktree_repo.clone()?),
    })
}

/// Worktrees of finished runs that are still on disk.
pub fn prune_targets(rows: Vec<RunRow>) -> Vec<(RunRow, Created)> {
    rows.into_iter()
        .filter(|r| r.state.is_terminal())
        .filter_map(|r| created_of(&r).map(|c| (r, c)))
        .filter(|(_, c)| c.path.is_dir())
        .collect()
}

/// Removes one worktree and its branch (even unmerged) and records `worktree_removed`.
pub fn prune_one(
    store: &Store,
    run: &RunRow,
    c: &Created,
    keep_target_dirs: bool,
) -> Result<(), String> {
    let target = target_dir::pending_target_dir(&c.path, keep_target_dirs);
    remove(c, true)?;
    if let Some(target) = target {
        target_dir::delete_target_dir(&target);
    }
    store
        .append_event(&Event {
            id: new_id(),
            session_id: run.session_id.clone(),
            run_id: Some(run.id.clone()),
            ts: Utc::now(),
            event_type: EventType::WorktreeRemoved,
            data: json!({"path": c.path, "branch": c.branch, "pruned": true}),
        })
        .map_err(|e| e.to_string())?;
    // Nothing left to resume in: drop the run's checks and resume intent too.
    let _ = store.delete_run_meta(&run.id);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use so_core::{Harness, Isolation, RunState, SessionKind};
    use so_store::SessionRow;

    use super::*;
    use crate::runs::worktree;

    fn init_repo(dir: &Path) {
        for args in [
            vec!["init"],
            vec!["config", "user.email", "t@example.com"],
            vec!["config", "user.name", "Test"],
            vec!["commit", "--allow-empty", "-m", "init"],
        ] {
            let out = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(&args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
        }
    }

    fn setup_prune_case(keep: bool) -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let repo_dir = tmp.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        init_repo(&repo_dir);

        let info = worktree::repo_info(&repo_dir).unwrap();
        let run_id = new_id();
        let created = worktree::create(
            &info,
            "{repo_parent}/{repo}-worktrees",
            "so/",
            "prune-test",
            &run_id,
        )
        .unwrap();

        let wt_name = created.path.file_name().unwrap();
        let target_dir = tmp.path().join("cargo-cache").join(wt_name);
        std::fs::create_dir_all(&target_dir).unwrap();
        std::fs::create_dir_all(created.path.join(".cargo")).unwrap();
        std::fs::write(
            created.path.join(".cargo/config.toml"),
            format!(
                "[build]\ntarget-dir = {:?}\n",
                target_dir.display().to_string()
            ),
        )
        .unwrap();

        let store = Store::open_in_memory().unwrap();
        let session = SessionRow {
            id: new_id(),
            kind: SessionKind::Orchestrator,
            client: "t".into(),
            cwd: None,
            account: None,
            pid: None,
            started_at: Utc::now(),
            ended_at: None,
            status: "active".into(),
        };
        store.insert_session(&session).unwrap();
        let run = RunRow {
            id: run_id,
            session_id: session.id,
            parent_run_id: None,
            depth: 1,
            name: None,
            agent: None,
            choice_id: None,
            harness: Harness::Claude,
            account: Some("claude-t".into()),
            model: None,
            effort: None,
            cwd: Some(repo_dir.to_string_lossy().into_owned()),
            worktree_path: Some(created.path.to_string_lossy().into_owned()),
            branch: Some(created.branch.clone()),
            native_session_id: None,
            state: RunState::Succeeded,
            review: false,
            output_schema: None,
            result_json: None,
            checkpoints_json: None,
            report_json: None,
            error_kind: None,
            prompt: None,
            created_at: Utc::now(),
            started_at: None,
            finished_at: None,
            isolation: Isolation::Worktree,
            max_turns: None,
            worktree_base: Some(created.base.clone()),
            worktree_repo: Some(repo_dir.to_string_lossy().into_owned()),
            timeout_ms: None,
        };
        store.insert_run(&run).unwrap();

        prune_one(&store, &run, &created, keep).unwrap();
        assert!(!created.path.exists(), "worktree should be pruned");
        (tmp, target_dir)
    }

    #[test]
    fn prune_one_deletes_target_dir_unless_keep_is_true() {
        let (_tmp, target_deleted) = setup_prune_case(false);
        assert!(
            !target_deleted.exists(),
            "prune_one with keep=false must delete target dir"
        );

        let (_tmp2, target_kept) = setup_prune_case(true);
        assert!(
            target_kept.exists(),
            "prune_one with keep=true must keep target dir"
        );
    }
}
