//! Per-run cargo target dir cleanup.

use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Deserialize)]
struct CargoConfig {
    build: Option<BuildConfig>,
}

#[derive(Deserialize)]
struct BuildConfig {
    #[serde(rename = "target-dir")]
    target_dir: Option<String>,
}

fn is_safe_target_dir(worktree: &Path, target: &Path) -> bool {
    if !target.is_absolute() {
        tracing::debug!(
            worktree = %worktree.display(),
            target = %target.display(),
            "refusing non-absolute cargo target-dir"
        );
        return false;
    }
    let Some(wt_name) = worktree.file_name() else {
        return false;
    };
    if target.file_name() != Some(wt_name) {
        tracing::debug!(
            worktree = %worktree.display(),
            target = %target.display(),
            "refusing cargo target-dir whose last component does not match worktree name"
        );
        return false;
    }
    if worktree.starts_with(target) {
        tracing::debug!(
            worktree = %worktree.display(),
            target = %target.display(),
            "refusing cargo target-dir that is the worktree or an ancestor"
        );
        return false;
    }
    if let (Ok(canon_wt), Ok(canon_target)) = (
        std::fs::canonicalize(worktree),
        std::fs::canonicalize(target),
    ) && canon_wt.starts_with(&canon_target)
    {
        tracing::debug!(
            worktree = %worktree.display(),
            target = %target.display(),
            "refusing canonical cargo target-dir that is the worktree or an ancestor"
        );
        return false;
    }
    true
}

/// Reads and validates `[build] target-dir` from `<worktree>/.cargo/config.toml`.
pub(crate) fn read_target_dir(worktree: &Path) -> Option<PathBuf> {
    let config_path = worktree.join(".cargo").join("config.toml");
    let text = std::fs::read_to_string(&config_path).ok()?;
    let parsed: CargoConfig = match toml::from_str(&text) {
        Ok(c) => c,
        Err(e) => {
            tracing::debug!(path = %config_path.display(), error = %e, "ignoring unreadable cargo config.toml");
            return None;
        }
    };
    let raw = parsed.build.and_then(|b| b.target_dir)?;
    let target = PathBuf::from(raw);
    is_safe_target_dir(worktree, &target).then_some(target)
}

/// Deletes `target` if it exists; logs a warning on failure.
pub(crate) fn delete_target_dir(target: &Path) {
    if !target.exists() {
        return;
    }
    if let Err(e) = std::fs::remove_dir_all(target) {
        tracing::warn!(target = %target.display(), error = %e, "could not remove cargo target-dir");
    }
}

/// Reads, validates, and removes the target dir for `worktree` unless `keep` is true.
#[cfg(test)]
pub(crate) fn remove_target_dir(worktree: &Path, keep: bool) {
    if keep {
        return;
    }
    if let Some(target) = read_target_dir(worktree) {
        delete_target_dir(&target);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_cargo_config(worktree: &Path, target_dir: &Path) {
        let cargo_dir = worktree.join(".cargo");
        std::fs::create_dir_all(&cargo_dir).unwrap();
        std::fs::write(
            cargo_dir.join("config.toml"),
            format!(
                "[build]\ntarget-dir = {:?}\n",
                target_dir.display().to_string()
            ),
        )
        .unwrap();
    }

    #[test]
    fn deletes_matching_target_dir() {
        let root = tempfile::tempdir().unwrap();
        let wt = root.path().join("my-worktree-1234");
        let target = root.path().join("cache").join("my-worktree-1234");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::create_dir_all(target.join("debug")).unwrap();
        write_cargo_config(&wt, &target);

        remove_target_dir(&wt, false);
        assert!(!target.exists(), "matching target dir should be deleted");
    }

    #[test]
    fn keep_flag_skips_deletion() {
        let root = tempfile::tempdir().unwrap();
        let wt = root.path().join("my-worktree-1234");
        let target = root.path().join("cache").join("my-worktree-1234");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        write_cargo_config(&wt, &target);

        remove_target_dir(&wt, true);
        assert!(target.exists(), "keep=true must not delete target dir");
    }

    #[test]
    fn refuses_mismatched_name() {
        let root = tempfile::tempdir().unwrap();
        let wt = root.path().join("my-worktree-1234");
        let target = root.path().join("cache").join("other-dir");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        write_cargo_config(&wt, &target);

        remove_target_dir(&wt, false);
        assert!(target.exists(), "mismatched name must not be deleted");
    }

    #[test]
    fn refuses_relative_path() {
        let root = tempfile::tempdir().unwrap();
        let wt = root.path().join("my-worktree-1234");
        std::fs::create_dir_all(&wt).unwrap();
        let rel = Path::new("cache/my-worktree-1234");
        let rel_abs = wt.join(rel);
        std::fs::create_dir_all(&rel_abs).unwrap();
        write_cargo_config(&wt, rel);

        remove_target_dir(&wt, false);
        assert!(rel_abs.exists(), "relative target-dir must not be deleted");
    }

    #[test]
    fn refuses_worktree_itself_and_ancestor() {
        let root = tempfile::tempdir().unwrap();
        let wt = root.path().join("same-name").join("same-name");
        std::fs::create_dir_all(&wt).unwrap();
        write_cargo_config(&wt, &wt);

        remove_target_dir(&wt, false);
        assert!(wt.exists(), "worktree itself must not be deleted");

        let ancestor = root.path().join("same-name");
        write_cargo_config(&wt, &ancestor);
        remove_target_dir(&wt, false);
        assert!(
            ancestor.exists(),
            "ancestor of worktree must not be deleted"
        );
    }

    #[test]
    fn noop_when_config_missing() {
        let root = tempfile::tempdir().unwrap();
        let wt = root.path().join("my-worktree-1234");
        std::fs::create_dir_all(&wt).unwrap();

        remove_target_dir(&wt, false);
        assert!(wt.exists());
    }
}
