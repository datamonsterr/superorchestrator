//! Filesystem layout of the superorchestrator config directory (SPEC 16) and the supervisor socket.

use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

pub use crate::env::EnvFn;
use crate::env::{non_empty, process_env, var as env_var};
use crate::error::{CoreError, Result};

/// Operating system family, for the socket location.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Linux,
    MacOs,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Linux
        }
    }
}

/// Expands a leading `~` or `~/` using `HOME`.
pub fn expand_tilde(s: &str) -> Result<PathBuf> {
    expand_tilde_with(&process_env, s)
}

/// [`expand_tilde`] with an injected environment. Errors when the path starts
/// with `~` and `HOME` is unset. `~user` forms are left as they are.
pub fn expand_tilde_with(env: EnvFn<'_>, s: &str) -> Result<PathBuf> {
    if s != "~" && !s.starts_with("~/") {
        return Ok(PathBuf::from(s));
    }
    let home = non_empty(env, "HOME").ok_or(CoreError::NoHomeDir)?;
    Ok(match s.strip_prefix("~/") {
        Some(rest) => PathBuf::from(home).join(rest),
        None => PathBuf::from(home),
    })
}

/// Paths under the config directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub config_dir: PathBuf,
}

impl Paths {
    /// Resolves the config directory from the process environment, migrating a legacy
    /// `superorchestrator` directory when no env override is set.
    pub fn resolve() -> Result<Self> {
        Self::resolve_and_migrate_with(&process_env, Platform::current(), &|a, b| {
            std::fs::rename(a, b)
        })
    }

    /// Resolves the config directory: `SO_CONFIG_DIR`, then `SUPERORCHESTRATOR_CONFIG_DIR`,
    /// then (Linux) `$XDG_CONFIG_HOME/so`, then `~/.config/so`.
    pub fn resolve_with(env: EnvFn<'_>, platform: Platform) -> Result<Self> {
        if let Some(dir) = env_var(env, "CONFIG_DIR") {
            return Ok(Self::from_dir(expand_tilde_with(env, &dir)?));
        }
        if platform == Platform::Linux
            && let Some(xdg) = non_empty(env, "XDG_CONFIG_HOME")
            && Path::new(&xdg).is_absolute()
        {
            return Ok(Self::from_dir(PathBuf::from(xdg).join("so")));
        }
        let home = non_empty(env, "HOME").ok_or(CoreError::NoHomeDir)?;
        Ok(Self::from_dir(
            PathBuf::from(home).join(".config").join("so"),
        ))
    }

    /// Resolves the config directory and, when no env override is set, migrates a legacy
    /// `superorchestrator` directory into `so` with a compatibility symlink.
    pub fn resolve_and_migrate_with(
        env: EnvFn<'_>,
        platform: Platform,
        rename_fn: &dyn Fn(&Path, &Path) -> std::io::Result<()>,
    ) -> Result<Self> {
        let resolved = Self::resolve_with(env, platform)?;
        if env_var(env, "CONFIG_DIR").is_some() {
            return Ok(resolved);
        }
        let legacy_dir = resolved.config_dir.with_file_name("superorchestrator");
        let dir = migrate_legacy(&legacy_dir, &resolved.config_dir, rename_fn);
        Ok(Self::from_dir(dir))
    }

    pub fn from_dir(dir: PathBuf) -> Self {
        Self { config_dir: dir }
    }

    pub fn config_toml(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }
    pub fn models_toml(&self) -> PathBuf {
        self.config_dir.join("models.toml")
    }
    pub fn accounts_dir(&self) -> PathBuf {
        self.config_dir.join("accounts")
    }
    pub fn account_file(&self, name: &str) -> PathBuf {
        self.accounts_dir().join(format!("{name}.toml"))
    }
    pub fn agents_dir(&self) -> PathBuf {
        self.config_dir.join("agents")
    }
    pub fn workflows_dir(&self) -> PathBuf {
        self.config_dir.join("workflows")
    }
    pub fn state_db(&self) -> PathBuf {
        self.config_dir.join("state.db")
    }
    pub fn runs_dir(&self) -> PathBuf {
        self.config_dir.join("runs")
    }
    pub fn run_dir(&self, run_id: &str) -> PathBuf {
        self.runs_dir().join(run_id)
    }
    /// The run's private temp dir, exposed to its harness as `TMPDIR` and removed when the run ends.
    pub fn run_tmp_dir(&self, run_id: &str) -> PathBuf {
        run_tmp_dir(&self.run_dir(run_id))
    }
    pub fn logs_dir(&self) -> PathBuf {
        self.config_dir.join("logs")
    }
    pub fn wrappers_bak_dir(&self) -> PathBuf {
        self.config_dir.join("wrappers.bak")
    }
    pub fn legacy_backup_dir(&self, ts: &str) -> PathBuf {
        self.config_dir.join("legacy-backup").join(ts)
    }

    /// Supervisor socket path from the process environment (server bind path).
    pub fn socket_path() -> Result<PathBuf> {
        socket_path_with(&process_env, Platform::current())
    }

    /// Supervisor socket path for clients, falling back to a running legacy socket.
    pub fn client_socket_path() -> Result<PathBuf> {
        client_socket_path_with(&process_env, Platform::current())
    }
}

fn migrate_legacy(
    legacy_dir: &Path,
    new_dir: &Path,
    rename_fn: &dyn Fn(&Path, &Path) -> std::io::Result<()>,
) -> PathBuf {
    if std::fs::symlink_metadata(new_dir).is_ok() {
        return new_dir.to_path_buf();
    }
    let Ok(meta) = std::fs::symlink_metadata(legacy_dir) else {
        return new_dir.to_path_buf();
    };
    if !meta.file_type().is_dir() {
        return new_dir.to_path_buf();
    }
    if let Err(err) = rename_fn(legacy_dir, new_dir) {
        tracing::warn!(
            legacy = %legacy_dir.display(),
            new = %new_dir.display(),
            error = %err,
            "could not migrate legacy config directory; using legacy directory"
        );
        return legacy_dir.to_path_buf();
    }
    if let Err(err) = std::os::unix::fs::symlink(new_dir, legacy_dir) {
        tracing::warn!(
            legacy = %legacy_dir.display(),
            new = %new_dir.display(),
            error = %err,
            "migrated config directory but could not create legacy symlink"
        );
    }
    new_dir.to_path_buf()
}

/// The temp dir of the run whose state dir is `run_dir`.
pub fn run_tmp_dir(run_dir: &Path) -> PathBuf {
    run_dir.join("tmp")
}

/// Socket path: `SO_SOCKET` > `SUPERORCHESTRATOR_SOCKET`; else on Linux `$XDG_RUNTIME_DIR/so.sock`
/// (or `/run/user/<uid>/so.sock` when the env is absent and safe, preserving
/// an existing `/tmp/superorchestrator-<uid>/` socket if the standard socket does not exist);
/// on macOS `~/Library/Caches/superorchestrator/sock`.
pub fn socket_path_with(env: EnvFn<'_>, platform: Platform) -> Result<PathBuf> {
    if let Some(p) = env_var(env, "SOCKET") {
        return expand_tilde_with(env, &p);
    }
    socket_path_for_filename(env, platform, "so.sock")
}

/// Client-side socket path: honours `SO_SOCKET` > `SUPERORCHESTRATOR_SOCKET`, otherwise
/// returns `so.sock` if it exists, falling back to `superorchestrator.sock` only when a
/// legacy supervisor is actively listening on it.
pub fn client_socket_path_with(env: EnvFn<'_>, platform: Platform) -> Result<PathBuf> {
    if let Some(p) = env_var(env, "SOCKET") {
        return expand_tilde_with(env, &p);
    }
    let new_sock = socket_path_for_filename(env, platform, "so.sock")?;
    if new_sock.exists() {
        return Ok(new_sock);
    }
    let legacy_sock = socket_path_for_filename(env, platform, "superorchestrator.sock")?;
    if std::os::unix::net::UnixStream::connect(&legacy_sock).is_ok() {
        return Ok(legacy_sock);
    }
    Ok(new_sock)
}

fn socket_path_for_filename(env: EnvFn<'_>, platform: Platform, filename: &str) -> Result<PathBuf> {
    match platform {
        Platform::MacOs => {
            let home = non_empty(env, "HOME").ok_or(CoreError::NoHomeDir)?;
            Ok(PathBuf::from(home)
                .join("Library/Caches/superorchestrator")
                .join("sock"))
        }
        Platform::Linux => {
            let uid = rustix::process::geteuid().as_raw();
            let tmp_sock = PathBuf::from(format!("/tmp/superorchestrator-{uid}")).join(filename);
            if let Some(rt) = non_empty(env, "XDG_RUNTIME_DIR") {
                if Path::new(&rt).is_absolute() {
                    return Ok(PathBuf::from(rt).join(filename));
                }
                return Ok(tmp_sock);
            }
            let standard_dir = PathBuf::from(format!("/run/user/{uid}"));
            Ok(resolve_linux_socket(&standard_dir, tmp_sock, uid, filename))
        }
    }
}

fn is_socket(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket())
}

fn safe_runtime_dir(path: &Path, expected_uid: u32) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.is_dir() {
        return false;
    }
    meta.uid() == expected_uid && (meta.mode() & 0o777) == 0o700
}

fn resolve_linux_socket(
    standard_dir: &Path,
    tmp_sock: PathBuf,
    uid: u32,
    filename: &str,
) -> PathBuf {
    let standard_sock = standard_dir.join(filename);
    if safe_runtime_dir(standard_dir, uid) && (is_socket(&standard_sock) || !is_socket(&tmp_sock)) {
        standard_sock
    } else {
        tmp_sock
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
        let m: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| m.get(k).cloned()
    }

    #[test]
    fn run_tmp_dir_is_under_the_run_dir() {
        let p = Paths::from_dir(PathBuf::from("/c"));
        assert_eq!(p.run_tmp_dir("r1"), PathBuf::from("/c/runs/r1/tmp"));
        assert_eq!(run_tmp_dir(&p.run_dir("r1")), p.run_tmp_dir("r1"));
    }

    #[test]
    fn config_dir_env_override_wins() {
        let env = env_of(&[
            ("SUPERORCHESTRATOR_CONFIG_DIR", "/x/y"),
            ("XDG_CONFIG_HOME", "/xdg"),
            ("HOME", "/home/u"),
        ]);
        let p = Paths::resolve_with(&env, Platform::Linux).unwrap();
        assert_eq!(p.config_dir, PathBuf::from("/x/y"));
    }

    #[test]
    fn config_dir_xdg_on_linux_only() {
        let env = env_of(&[("XDG_CONFIG_HOME", "/xdg"), ("HOME", "/home/u")]);
        assert_eq!(
            Paths::resolve_with(&env, Platform::Linux)
                .unwrap()
                .config_dir,
            PathBuf::from("/xdg/so")
        );
        assert_eq!(
            Paths::resolve_with(&env, Platform::MacOs)
                .unwrap()
                .config_dir,
            PathBuf::from("/home/u/.config/so")
        );
    }

    #[test]
    fn config_dir_home_default_and_missing_home() {
        let env = env_of(&[("HOME", "/home/u")]);
        assert_eq!(
            Paths::resolve_with(&env, Platform::Linux)
                .unwrap()
                .config_dir,
            PathBuf::from("/home/u/.config/so")
        );
        let none = env_of(&[]);
        assert!(Paths::resolve_with(&none, Platform::Linux).is_err());
    }

    #[test]
    fn layout() {
        let p = Paths::from_dir(PathBuf::from("/c"));
        assert_eq!(p.config_toml(), PathBuf::from("/c/config.toml"));
        assert_eq!(p.models_toml(), PathBuf::from("/c/models.toml"));
        assert_eq!(
            p.account_file("codex-acc2"),
            PathBuf::from("/c/accounts/codex-acc2.toml")
        );
        assert_eq!(p.agents_dir(), PathBuf::from("/c/agents"));
        assert_eq!(p.workflows_dir(), PathBuf::from("/c/workflows"));
        assert_eq!(p.state_db(), PathBuf::from("/c/state.db"));
        assert_eq!(p.run_dir("r1"), PathBuf::from("/c/runs/r1"));
        assert_eq!(p.logs_dir(), PathBuf::from("/c/logs"));
        assert_eq!(p.wrappers_bak_dir(), PathBuf::from("/c/wrappers.bak"));
        assert_eq!(
            p.legacy_backup_dir("T"),
            PathBuf::from("/c/legacy-backup/T")
        );
    }

    #[test]
    fn tilde_expansion() {
        let env = env_of(&[("HOME", "/home/u")]);
        assert_eq!(
            expand_tilde_with(&env, "~/.codex").unwrap(),
            PathBuf::from("/home/u/.codex")
        );
        assert_eq!(
            expand_tilde_with(&env, "~").unwrap(),
            PathBuf::from("/home/u")
        );
        assert_eq!(
            expand_tilde_with(&env, "/abs/~/x").unwrap(),
            PathBuf::from("/abs/~/x")
        );
        assert_eq!(
            expand_tilde_with(&env, "~other/x").unwrap(),
            PathBuf::from("~other/x")
        );
        let none = env_of(&[]);
        assert!(expand_tilde_with(&none, "~/x").is_err());
        assert!(expand_tilde_with(&none, "~").is_err());
        assert_eq!(expand_tilde_with(&none, "/x").unwrap(), PathBuf::from("/x"));
    }

    #[test]
    fn socket_selection() {
        let env = env_of(&[
            ("SUPERORCHESTRATOR_SOCKET", "/s.sock"),
            ("XDG_RUNTIME_DIR", "/run/u"),
        ]);
        assert_eq!(
            socket_path_with(&env, Platform::Linux).unwrap(),
            PathBuf::from("/s.sock")
        );

        let env = env_of(&[("XDG_RUNTIME_DIR", "/run/user/1000"), ("HOME", "/h")]);
        assert_eq!(
            socket_path_with(&env, Platform::Linux).unwrap(),
            PathBuf::from("/run/user/1000/so.sock")
        );

        let env = env_of(&[("XDG_RUNTIME_DIR", "relative/dir")]);
        let p = socket_path_with(&env, Platform::Linux).unwrap();
        assert!(
            p.to_string_lossy().starts_with("/tmp/superorchestrator-"),
            "{p:?}"
        );

        let env = env_of(&[("HOME", "/home/u")]);
        assert_eq!(
            socket_path_with(&env, Platform::MacOs).unwrap(),
            PathBuf::from("/home/u/Library/Caches/superorchestrator/sock")
        );
    }

    #[test]
    fn safe_runtime_dir_checks_ownership_mode_and_type() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::Builder::new()
            .prefix("so-rt-")
            .tempdir_in("/tmp")
            .unwrap();
        let uid = rustix::process::geteuid().as_raw();

        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        // Mode 0700 owned by current uid is accepted
        assert!(safe_runtime_dir(tmp.path(), uid));

        // Wrong uid
        assert!(!safe_runtime_dir(tmp.path(), uid.wrapping_add(1)));

        // Mode 0755 rejected (requires exact 0700)
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!safe_runtime_dir(tmp.path(), uid));

        // Mode 0777 rejected
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(!safe_runtime_dir(tmp.path(), uid));

        // Restore 0700
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(safe_runtime_dir(tmp.path(), uid));

        // Symlink rejected
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(tmp.path(), &link).unwrap();
        assert!(!safe_runtime_dir(&link, uid));

        // File rejected
        let file = tmp.path().join("file");
        std::fs::write(&file, b"x").unwrap();
        assert!(!safe_runtime_dir(&file, uid));

        // Missing path rejected
        assert!(!safe_runtime_dir(&tmp.path().join("missing"), uid));
    }

    #[test]
    fn is_socket_identifies_sockets() {
        let tmp = tempfile::Builder::new()
            .prefix("so-sk-")
            .tempdir_in("/tmp")
            .unwrap();
        let sock_path = tmp.path().join("s.sock");

        assert!(!is_socket(&sock_path));

        let file_path = tmp.path().join("f");
        std::fs::write(&file_path, b"").unwrap();
        assert!(!is_socket(&file_path));

        let listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        assert!(is_socket(&sock_path));

        // Dropping the listener leaves socket file on disk, which remains a socket file type
        drop(listener);
        assert!(is_socket(&sock_path));
    }

    #[test]
    fn resolve_linux_socket_branches() {
        let tmp = tempfile::Builder::new()
            .prefix("so-rl-")
            .tempdir_in("/tmp")
            .unwrap();
        let uid = rustix::process::geteuid().as_raw();

        let standard_dir = tmp.path().join("standard");
        let tmp_dir = tmp.path().join("tmp");
        std::fs::create_dir_all(&standard_dir).unwrap();
        std::fs::create_dir_all(&tmp_dir).unwrap();

        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&standard_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        let standard_sock = standard_dir.join("so.sock");
        let tmp_sock = tmp_dir.join("so.sock");

        // 1. Neither socket exists, standard dir is safe -> returns standard_sock
        assert_eq!(
            resolve_linux_socket(&standard_dir, tmp_sock.clone(), uid, "so.sock"),
            standard_sock
        );

        // 2. tmp_sock exists, standard_sock does not -> preserves tmp_sock
        let _tmp_listener = std::os::unix::net::UnixListener::bind(&tmp_sock).unwrap();
        assert_eq!(
            resolve_linux_socket(&standard_dir, tmp_sock.clone(), uid, "so.sock"),
            tmp_sock
        );

        // 3. Both sockets exist -> standard_sock wins
        let _std_listener = std::os::unix::net::UnixListener::bind(&standard_sock).unwrap();
        assert_eq!(
            resolve_linux_socket(&standard_dir, tmp_sock.clone(), uid, "so.sock"),
            standard_sock
        );

        // 4. Standard dir unsafe (e.g. mode 0755) -> falls back to tmp_sock
        std::fs::set_permissions(&standard_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            resolve_linux_socket(&standard_dir, tmp_sock, uid, "so.sock"),
            tmp_dir.join("so.sock")
        );
    }

    #[test]
    fn config_dir_so_precedence_over_legacy_xdg_and_home() {
        let both = env_of(&[
            ("SO_CONFIG_DIR", "/so/dir"),
            ("SUPERORCHESTRATOR_CONFIG_DIR", "/old/dir"),
            ("XDG_CONFIG_HOME", "/xdg"),
            ("HOME", "/home/u"),
        ]);
        assert_eq!(
            Paths::resolve_with(&both, Platform::Linux)
                .unwrap()
                .config_dir,
            PathBuf::from("/so/dir")
        );

        let empty_so = env_of(&[
            ("SO_CONFIG_DIR", ""),
            ("SUPERORCHESTRATOR_CONFIG_DIR", "/old/dir"),
            ("XDG_CONFIG_HOME", "/xdg"),
            ("HOME", "/home/u"),
        ]);
        assert_eq!(
            Paths::resolve_with(&empty_so, Platform::Linux)
                .unwrap()
                .config_dir,
            PathBuf::from("/old/dir")
        );

        let xdg = env_of(&[("XDG_CONFIG_HOME", "/xdg"), ("HOME", "/home/u")]);
        assert_eq!(
            Paths::resolve_with(&xdg, Platform::Linux)
                .unwrap()
                .config_dir,
            PathBuf::from("/xdg/so")
        );

        let home_only = env_of(&[("HOME", "/home/u")]);
        assert_eq!(
            Paths::resolve_with(&home_only, Platform::Linux)
                .unwrap()
                .config_dir,
            PathBuf::from("/home/u/.config/so")
        );
    }

    #[test]
    fn migrate_legacy_moves_and_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let xdg = tmp.path().join("xdg");
        let legacy = xdg.join("superorchestrator");
        let new_dir = xdg.join("so");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("config.toml"), "ok = true\n").unwrap();

        let xdg_s = xdg.to_string_lossy().into_owned();
        let home_s = tmp.path().to_string_lossy().into_owned();
        let env = env_of(&[("XDG_CONFIG_HOME", &xdg_s), ("HOME", &home_s)]);

        let resolved =
            Paths::resolve_and_migrate_with(&env, Platform::Linux, &|a, b| std::fs::rename(a, b))
                .unwrap();
        assert_eq!(resolved.config_dir, new_dir);
        assert!(new_dir.join("config.toml").is_file());
        let meta = std::fs::symlink_metadata(&legacy).unwrap();
        assert!(meta.file_type().is_symlink());
        assert_eq!(std::fs::read_link(&legacy).unwrap(), new_dir);
    }

    #[test]
    fn migrate_legacy_noop_when_new_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let xdg = tmp.path().join("xdg");
        let legacy = xdg.join("superorchestrator");
        let new_dir = xdg.join("so");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::create_dir_all(&new_dir).unwrap();
        std::fs::write(legacy.join("old.txt"), "old").unwrap();
        std::fs::write(new_dir.join("new.txt"), "new").unwrap();

        let xdg_s = xdg.to_string_lossy().into_owned();
        let env = env_of(&[("XDG_CONFIG_HOME", &xdg_s), ("HOME", &xdg_s)]);
        let resolved =
            Paths::resolve_and_migrate_with(&env, Platform::Linux, &|a, b| std::fs::rename(a, b))
                .unwrap();
        assert_eq!(resolved.config_dir, new_dir);
        assert!(legacy.is_dir());
        assert!(
            !std::fs::symlink_metadata(&legacy)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(legacy.join("old.txt").is_file());
        assert!(new_dir.join("new.txt").is_file());
    }

    #[test]
    fn migrate_legacy_noop_with_env_override() {
        let tmp = tempfile::tempdir().unwrap();
        let xdg = tmp.path().join("xdg");
        let legacy = xdg.join("superorchestrator");
        let new_dir = xdg.join("so");
        let custom = tmp.path().join("custom");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("config.toml"), "ok = true\n").unwrap();

        let xdg_s = xdg.to_string_lossy().into_owned();
        let custom_s = custom.to_string_lossy().into_owned();
        for key in ["SO_CONFIG_DIR", "SUPERORCHESTRATOR_CONFIG_DIR"] {
            let env = env_of(&[(key, &custom_s), ("XDG_CONFIG_HOME", &xdg_s)]);
            let resolved = Paths::resolve_and_migrate_with(&env, Platform::Linux, &|a, b| {
                std::fs::rename(a, b)
            })
            .unwrap();
            assert_eq!(resolved.config_dir, custom);
            assert!(!new_dir.exists());
            assert!(
                !std::fs::symlink_metadata(&legacy)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
        }
    }

    #[test]
    fn migrate_legacy_noop_when_legacy_is_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let xdg = tmp.path().join("xdg");
        let target = tmp.path().join("elsewhere");
        let legacy = xdg.join("superorchestrator");
        let new_dir = xdg.join("so");
        std::fs::create_dir_all(&xdg).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        std::os::unix::fs::symlink(&target, &legacy).unwrap();

        let xdg_s = xdg.to_string_lossy().into_owned();
        let env = env_of(&[("XDG_CONFIG_HOME", &xdg_s), ("HOME", &xdg_s)]);
        let resolved =
            Paths::resolve_and_migrate_with(&env, Platform::Linux, &|a, b| std::fs::rename(a, b))
                .unwrap();
        assert_eq!(resolved.config_dir, new_dir);
        assert!(!new_dir.exists());
        assert!(
            std::fs::symlink_metadata(&legacy)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[test]
    fn migrate_legacy_falls_back_when_rename_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let xdg = tmp.path().join("xdg");
        let legacy = xdg.join("superorchestrator");
        let new_dir = xdg.join("so");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("config.toml"), "ok = true\n").unwrap();

        let xdg_s = xdg.to_string_lossy().into_owned();
        let env = env_of(&[("XDG_CONFIG_HOME", &xdg_s), ("HOME", &xdg_s)]);
        let fail_rename =
            |_: &Path, _: &Path| -> std::io::Result<()> { Err(std::io::Error::other("EXDEV")) };
        let resolved =
            Paths::resolve_and_migrate_with(&env, Platform::Linux, &fail_rename).unwrap();
        assert_eq!(resolved.config_dir, legacy);
        assert!(!new_dir.exists());
        assert!(legacy.join("config.toml").is_file());
    }

    #[test]
    fn socket_new_and_legacy_client_fallback() {
        let tmp = tempfile::Builder::new()
            .prefix("so-cs-")
            .tempdir_in("/tmp")
            .unwrap();
        let rt = tmp.path().join("rt");
        std::fs::create_dir_all(&rt).unwrap();
        let rt_s = rt.to_string_lossy().into_owned();

        // Env override: SO_SOCKET wins over SUPERORCHESTRATOR_SOCKET
        let env_both = env_of(&[
            ("SO_SOCKET", "/new.sock"),
            ("SUPERORCHESTRATOR_SOCKET", "/old.sock"),
            ("XDG_RUNTIME_DIR", &rt_s),
        ]);
        assert_eq!(
            socket_path_with(&env_both, Platform::Linux).unwrap(),
            PathBuf::from("/new.sock")
        );
        assert_eq!(
            client_socket_path_with(&env_both, Platform::Linux).unwrap(),
            PathBuf::from("/new.sock")
        );

        let env_rt = env_of(&[("XDG_RUNTIME_DIR", &rt_s), ("HOME", "/h")]);
        let new_sock = rt.join("so.sock");
        let legacy_sock = rt.join("superorchestrator.sock");

        // Server always binds so.sock
        assert_eq!(
            socket_path_with(&env_rt, Platform::Linux).unwrap(),
            new_sock
        );

        // Neither exists -> client returns new_sock
        assert_eq!(
            client_socket_path_with(&env_rt, Platform::Linux).unwrap(),
            new_sock
        );

        // Only legacy exists -> client connects to legacy_sock
        let _legacy_listener = std::os::unix::net::UnixListener::bind(&legacy_sock).unwrap();
        assert_eq!(
            client_socket_path_with(&env_rt, Platform::Linux).unwrap(),
            legacy_sock
        );

        // Both exist -> client connects to new_sock
        let _new_listener = std::os::unix::net::UnixListener::bind(&new_sock).unwrap();
        assert_eq!(
            client_socket_path_with(&env_rt, Platform::Linux).unwrap(),
            new_sock
        );
    }

    #[test]
    fn client_socket_ignores_stale_legacy_socket() {
        let tmp = tempfile::Builder::new()
            .prefix("so-stale-")
            .tempdir_in("/tmp")
            .unwrap();
        let rt = tmp.path().join("rt");
        std::fs::create_dir_all(&rt).unwrap();
        let rt_s = rt.to_string_lossy().into_owned();
        let env_rt = env_of(&[("XDG_RUNTIME_DIR", &rt_s), ("HOME", "/h")]);

        let new_sock = rt.join("so.sock");
        let legacy_sock = rt.join("superorchestrator.sock");

        // Stale legacy socket (bound then dropped) with no so.sock -> new_sock
        let listener = std::os::unix::net::UnixListener::bind(&legacy_sock).unwrap();
        drop(listener);
        assert_eq!(
            client_socket_path_with(&env_rt, Platform::Linux).unwrap(),
            new_sock
        );

        // Plain file at legacy path with no so.sock -> new_sock
        std::fs::remove_file(&legacy_sock).unwrap();
        std::fs::write(&legacy_sock, b"").unwrap();
        assert_eq!(
            client_socket_path_with(&env_rt, Platform::Linux).unwrap(),
            new_sock
        );

        // Live legacy listener with no so.sock -> legacy_sock
        std::fs::remove_file(&legacy_sock).unwrap();
        let _live = std::os::unix::net::UnixListener::bind(&legacy_sock).unwrap();
        assert_eq!(
            client_socket_path_with(&env_rt, Platform::Linux).unwrap(),
            legacy_sock
        );
    }
}
