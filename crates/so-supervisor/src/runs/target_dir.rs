//! Per-run cargo target dir cleanup.

use std::path::{Component, Path, PathBuf};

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
    if target
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        tracing::debug!(
            worktree = %worktree.display(),
            target = %target.display(),
            "refusing cargo target-dir containing `..`"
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
    if let Ok(meta) = std::fs::symlink_metadata(target)
        && meta.file_type().is_symlink()
    {
        tracing::debug!(
            worktree = %worktree.display(),
            target = %target.display(),
            "refusing symlink cargo target-dir"
        );
        return false;
    }
    if let Ok(canon_target) = std::fs::canonicalize(target) {
        if canon_target.file_name() != Some(wt_name) {
            tracing::debug!(
                worktree = %worktree.display(),
                target = %target.display(),
                "refusing canonical cargo target-dir whose last component does not match worktree name"
            );
            return false;
        }
        let canon_wt = std::fs::canonicalize(worktree).unwrap_or_else(|_| worktree.to_path_buf());
        if canon_wt.starts_with(&canon_target) || worktree.starts_with(&canon_target) {
            tracing::debug!(
                worktree = %worktree.display(),
                target = %target.display(),
                "refusing canonical cargo target-dir that is the worktree or an ancestor"
            );
            return false;
        }
    }
    true
}

/// Reads and validates `[build] target-dir` from `<worktree>/.cargo/config.toml` unless `keep` is true.
pub(crate) fn pending_target_dir(worktree: &Path, keep: bool) -> Option<PathBuf> {
    if keep {
        return None;
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn remove_target_dir(worktree: &Path, keep: bool) {
        if let Some(target) = pending_target_dir(worktree, keep) {
            delete_target_dir(&target);
        }
    }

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

    #[test]
    fn refuses_parent_dir_traversal() {
        let root = tempfile::tempdir().unwrap();
        let wt = root.path().join("my-worktree-1234");
        let target = root.path().join("cache").join("my-worktree-1234");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        let traversal = root
            .path()
            .join("cache")
            .join("sub")
            .join("..")
            .join("my-worktree-1234");
        write_cargo_config(&wt, &traversal);

        remove_target_dir(&wt, false);
        assert!(target.exists(), "path containing `..` must not be deleted");
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlink_target_dir() {
        let root = tempfile::tempdir().unwrap();
        let wt = root.path().join("my-worktree-1234");
        let real_dir = root.path().join("real-other-name");
        let link = root.path().join("cache").join("my-worktree-1234");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::create_dir_all(&real_dir).unwrap();
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&real_dir, &link).unwrap();
        write_cargo_config(&wt, &link);

        remove_target_dir(&wt, false);
        assert!(
            link.symlink_metadata().is_ok(),
            "symlink must not be deleted"
        );
        assert!(real_dir.exists(), "symlink target must not be deleted");
    }
}
