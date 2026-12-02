//! `ui [--bind] [--port] [--token] [--install-service]`.
//!
//! The web server runs inside the supervisor. `ui` starts the supervisor if needed, asks it
//! to serve the UI (`ui_start`), prints the URL and opens the browser. `--install-service`
//! instead writes a systemd user unit or launchd agent that runs `daemon --foreground`, and
//! turns on `ui.enabled` so that supervisor serves the UI at start.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result};
use serde_json::json;
use so_core::proto::{METHOD_UI_START, UiStartParams, UiStartResult};
use so_core::{Config, Platform};

use super::runs::{connect, runtime};
use crate::cli::UiArgs;
use crate::ctx::Ctx;

pub const SYSTEMD_UNIT: &str = ".config/systemd/user/so.service";
pub const LAUNCHD_PLIST: &str = "Library/LaunchAgents/dev.so.plist";

const LEGACY_SYSTEMD_UNIT: &str = ".config/systemd/user/superorchestrator.service";
const LEGACY_SYSTEMD_WANTS: &str =
    ".config/systemd/user/default.target.wants/superorchestrator.service";
const LEGACY_SYSTEMD_DROPIN_DIR: &str = ".config/systemd/user/superorchestrator.service.d";
const SYSTEMD_DROPIN_DIR: &str = ".config/systemd/user/so.service.d";
const LEGACY_SYSTEMD_SERVICE: &str = "superorchestrator.service";
const LEGACY_LAUNCHD_PLIST: &str = "Library/LaunchAgents/dev.superorchestrator.plist";
const LEGACY_LAUNCHD_LABEL: &str = "dev.superorchestrator";

pub fn run(ctx: &Ctx, args: UiArgs) -> Result<()> {
    if args.install_service {
        return install_service(ctx, &args);
    }
    let params = UiStartParams {
        bind: args.bind.clone(),
        port: args.port,
        token: args.token.clone(),
    };
    let result: UiStartResult = runtime()?.block_on(async {
        let client = connect(ctx).await?;
        client
            .call(METHOD_UI_START, params)
            .await
            .map_err(|e| anyhow::anyhow!("could not start the UI: {e}"))
    })?;
    let opened = !args.no_open && open_browser(&result.url);
    ctx.emit(
        &json!({"ok": true, "url": result.url, "already_running": result.already_running, "opened": opened}),
        |w| {
            writeln!(w, "web UI: {}", result.url)?;
            if result.already_running && (args.bind.is_some() || args.port.is_some() || args.token.is_some()) {
                writeln!(w, "note: the UI was already running; --bind, --port and --token were ignored")?;
            }
            Ok(())
        },
    )
}

/// Opens `url` with `xdg-open` (Linux, only with a display) or `open` (macOS).
fn open_browser(url: &str) -> bool {
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return false;
        }
        "xdg-open"
    };
    Command::new(program)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

fn quote_systemd(arg: &str) -> String {
    // `%` starts a specifier in unit files, so it is doubled.
    let arg = arg.replace('%', "%%");
    if arg.contains([' ', '"', '\\']) {
        format!("\"{}\"", arg.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        arg
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The command the service runs.
fn service_argv(exe: &Path, config_dir: &Path) -> Vec<String> {
    vec![
        exe.to_string_lossy().into_owned(),
        "--config-dir".into(),
        config_dir.to_string_lossy().into_owned(),
        "daemon".into(),
        "--foreground".into(),
    ]
}

fn format_env_path_line(path: Option<&str>) -> Option<String> {
    let p = path.filter(|p| !p.is_empty() && !p.contains(['\n', '\r']))?;
    Some(format!(
        "Environment={}\n",
        quote_systemd(&format!("PATH={p}"))
    ))
}

fn format_env_file_line(env_file: &Path) -> Option<String> {
    let raw = env_file.to_string_lossy();
    if raw.contains(['\n', '\r']) {
        return None;
    }
    Some(format!("EnvironmentFile=-{}\n", raw.replace('%', "%%")))
}

pub fn systemd_unit(argv: &[String], env_file: &Path, path: Option<&str>) -> String {
    let exec = argv
        .iter()
        .map(|a| quote_systemd(a))
        .collect::<Vec<_>>()
        .join(" ");
    let env_line = format_env_path_line(path).unwrap_or_default();
    let env_file_line = format_env_file_line(env_file).unwrap_or_default();
    format!(
        "[Unit]\nDescription=SO supervisor and web UI\nAfter=network.target\n\n\
         [Service]\n{env_line}{env_file_line}ExecStart={exec}\nRestart=always\nRestartSec=5\n\n\
         [Install]\nWantedBy=default.target\n"
    )
}

pub fn launchd_plist(argv: &[String], log: &Path, path: Option<&str>) -> String {
    let args: String = argv
        .iter()
        .map(|a| format!("    <string>{}</string>\n", xml_escape(a)))
        .collect();
    let env_dict = match path.filter(|p| !p.is_empty()) {
        Some(p) => format!(
            "  <key>EnvironmentVariables</key>\n  <dict>\n    <key>PATH</key>\n    <string>{}</string>\n  </dict>\n",
            xml_escape(p)
        ),
        None => String::new(),
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n  <key>Label</key>\n  <string>dev.so</string>\n\
         \x20 <key>ProgramArguments</key>\n  <array>\n{args}  </array>\n\
         {env_dict}\x20 <key>RunAtLoad</key>\n  <true/>\n  <key>KeepAlive</key>\n  <true/>\n\
         \x20 <key>StandardErrorPath</key>\n  <string>{}</string>\n</dict>\n</plist>\n",
        xml_escape(&log.to_string_lossy())
    )
}

/// Removes a legacy service file if present, returning whether it existed.
fn remove_if_exists(path: &Path) -> Result<bool> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e)
            .with_context(|| format!("could not remove legacy service file {}", path.display())),
    }
}

struct LegacyMigration {
    migrated: Vec<PathBuf>,
    removed_units: Vec<PathBuf>,
    moved_dropin: Option<(PathBuf, PathBuf)>,
    warnings: Vec<String>,
    enable: String,
}

/// Removes any legacy service files for `platform` under `home` (and moves any
/// legacy systemd drop-in directory if the target does not exist yet), returning
/// the migrated paths, any warnings, and the enable command referencing `new_service_path`.
fn migrate_legacy_service(
    platform: Platform,
    home: &Path,
    new_service_path: &Path,
) -> Result<LegacyMigration> {
    let (legacy_paths, stop_prefix, base_enable) = match platform {
        Platform::Linux => (
            vec![
                home.join(LEGACY_SYSTEMD_UNIT),
                home.join(LEGACY_SYSTEMD_WANTS),
            ],
            format!("systemctl --user stop {LEGACY_SYSTEMD_SERVICE}; "),
            "systemctl --user daemon-reload && systemctl --user enable --now so.service".to_owned(),
        ),
        Platform::MacOs => (
            vec![home.join(LEGACY_LAUNCHD_PLIST)],
            format!("launchctl bootout gui/$(id -u)/{LEGACY_LAUNCHD_LABEL}; "),
            format!("launchctl load -w {}", new_service_path.display()),
        ),
    };

    let mut migrated = Vec::new();
    let mut removed_units = Vec::new();
    for old in legacy_paths {
        if remove_if_exists(&old)? {
            migrated.push(old.clone());
            removed_units.push(old);
        }
    }

    let mut moved_dropin = None;
    let mut warnings = Vec::new();
    if platform == Platform::Linux {
        let old_dropin = home.join(LEGACY_SYSTEMD_DROPIN_DIR);
        if old_dropin.symlink_metadata().is_ok() {
            let new_dropin = home.join(SYSTEMD_DROPIN_DIR);
            if new_dropin.symlink_metadata().is_ok() {
                warnings.push(format!(
                    "legacy drop-in directory {} was not moved because {} already exists",
                    old_dropin.display(),
                    new_dropin.display()
                ));
            } else {
                std::fs::rename(&old_dropin, &new_dropin).with_context(|| {
                    format!(
                        "could not move legacy drop-in directory {} to {}",
                        old_dropin.display(),
                        new_dropin.display()
                    )
                })?;
                migrated.push(old_dropin.clone());
                moved_dropin = Some((old_dropin, new_dropin));
            }
        }
    }

    let enable = if migrated.is_empty() {
        base_enable
    } else {
        format!("{stop_prefix}{base_enable}")
    };
    Ok(LegacyMigration {
        migrated,
        removed_units,
        moved_dropin,
        warnings,
        enable,
    })
}

fn install_service(ctx: &Ctx, args: &UiArgs) -> Result<()> {
    let host = ctx.host()?;
    let exe = std::env::current_exe().context("could not find this executable")?;
    let argv = service_argv(&exe, &ctx.paths.config_dir);
    let path_env = std::env::var_os("PATH")
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|p| !p.is_empty());
    let path_has_newline = path_env
        .as_deref()
        .is_some_and(|p| p.contains(['\n', '\r']));
    let (path, text): (PathBuf, String) = match host.platform {
        Platform::Linux => {
            let env_file = ctx.paths.config_dir.join("supervisor.env");
            if format_env_file_line(&env_file).is_none() {
                eprintln!(
                    "warning: omitted EnvironmentFile because {} contains a newline",
                    env_file.display()
                );
            }
            if path_has_newline {
                eprintln!("warning: omitted Environment=PATH because PATH contains a newline");
            }
            (
                host.home.join(SYSTEMD_UNIT),
                systemd_unit(&argv, &env_file, path_env.as_deref()),
            )
        }
        Platform::MacOs => {
            let log = ctx.paths.logs_dir().join("supervisor.log");
            (
                host.home.join(LAUNCHD_PLIST),
                launchd_plist(&argv, &log, path_env.as_deref()),
            )
        }
    };
    std::fs::create_dir_all(path.parent().context("no parent directory")?)
        .with_context(|| format!("could not create the directory of {}", path.display()))?;
    std::fs::write(&path, text).with_context(|| format!("could not write {}", path.display()))?;

    let migration = migrate_legacy_service(host.platform, &host.home, &path)?;
    for w in &migration.warnings {
        eprintln!("warning: {w}");
    }

    // The service runs the plain supervisor, so the UI must be switched on in config.
    Config::set_in_file(&ctx.paths, "ui.enabled", "true")?;
    if let Some(b) = &args.bind {
        Config::set_in_file(&ctx.paths, "ui.bind", &format!("\"{b}\""))?;
    }
    if let Some(p) = args.port {
        Config::set_in_file(&ctx.paths, "ui.port", &p.to_string())?;
    }
    if let Some(t) = &args.token {
        Config::set_in_file(&ctx.paths, "ui.token", &json!(t).to_string())?;
    }
    ctx.emit(
        &json!({
            "ok": true,
            "service": path,
            "enable": migration.enable,
            "migrated": migration.migrated,
        }),
        |w| {
            for old in &migration.removed_units {
                writeln!(
                    w,
                    "removed legacy unit {} (stop the running legacy service with the command below)",
                    old.display()
                )?;
            }
            if let Some((old, new)) = &migration.moved_dropin {
                writeln!(
                    w,
                    "moved legacy drop-in directory {} to {}",
                    old.display(),
                    new.display()
                )?;
            }
            writeln!(w, "wrote {}", path.display())?;
            if let Some(p) = path_env
                .as_deref()
                .filter(|_| !(host.platform == Platform::Linux && path_has_newline))
            {
                writeln!(
                    w,
                    "baked PATH={p} into service (re-run `so ui --install-service` to refresh)"
                )?;
            }
            writeln!(
                w,
                "set ui.enabled = true in {}",
                ctx.paths.config_toml().display()
            )?;
            writeln!(w, "enable it with:\n  {}", migration.enable)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_and_plist_run_the_foreground_daemon() {
        let argv = service_argv(Path::new("/opt/my app/so"), Path::new("/home/u/.config/so"));
        let env_file = Path::new("/home/u/.config/so/supervisor.env");
        let unit = systemd_unit(&argv, env_file, None);
        assert!(unit.contains("Description=SO supervisor and web UI"));
        assert!(unit.contains("EnvironmentFile=-/home/u/.config/so/supervisor.env\n"));
        assert!(unit.contains(
            "ExecStart=\"/opt/my app/so\" --config-dir /home/u/.config/so daemon --foreground"
        ));
        assert!(unit.contains("WantedBy=default.target"));
        assert!(!unit.contains("Environment="));
        assert_eq!(quote_systemd("/opt/100%/so"), "/opt/100%%/so");
        let plist = launchd_plist(&argv, Path::new("/tmp/a&b.log"), None);
        assert!(plist.contains("<string>dev.so</string>"));
        assert!(plist.contains("<string>--foreground</string>") && plist.contains("a&amp;b.log"));
        assert!(!plist.contains("EnvironmentVariables"));
    }

    #[test]
    fn unit_and_plist_include_path_when_present_and_omit_when_empty() {
        let argv = service_argv(Path::new("/usr/bin/so"), Path::new("/home/u/.config/so"));
        let env_file = Path::new("/home/u/my config/100%/supervisor.env");

        let unit = systemd_unit(
            &argv,
            env_file,
            Some("/opt/my tools/bin:/usr/100%/bin:/usr/bin"),
        );
        let env_pos = unit
            .find("Environment=\"PATH=/opt/my tools/bin:/usr/100%%/bin:/usr/bin\"\n")
            .expect("Environment=PATH= missing");
        let env_file_pos = unit
            .find("EnvironmentFile=-/home/u/my config/100%%/supervisor.env\n")
            .expect("EnvironmentFile= missing");
        assert!(
            env_file_pos > env_pos,
            "EnvironmentFile= must come after Environment= so file values win:\n{unit}"
        );
        assert!(!systemd_unit(&argv, env_file, Some("")).contains("Environment="));
        assert!(!systemd_unit(&argv, env_file, Some("/usr/bin\n/bin")).contains("Environment="));
        assert!(!systemd_unit(&argv, env_file, Some("/usr/bin\r/bin")).contains("Environment="));
        assert!(
            !systemd_unit(&argv, Path::new("/home/u/bad\npath/supervisor.env"), None)
                .contains("EnvironmentFile=")
        );

        let plist = launchd_plist(
            &argv,
            Path::new("/tmp/so.log"),
            Some("/opt/my tools/bin:/usr/100%/bin&more"),
        );
        assert!(
            plist.contains(
                "<key>EnvironmentVariables</key>\n  <dict>\n    <key>PATH</key>\n    <string>/opt/my tools/bin:/usr/100%/bin&amp;more</string>\n  </dict>"
            ),
            "{plist}"
        );
        assert!(
            !launchd_plist(&argv, Path::new("/tmp/so.log"), Some(""))
                .contains("EnvironmentVariables")
        );
    }

    #[test]
    fn migrate_legacy_service_linux_handles_fresh_unit_and_dangling_wants() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let new_path = home.join(SYSTEMD_UNIT);

        // Fresh install: nothing migrated, no stop prefix.
        let res = migrate_legacy_service(Platform::Linux, home, &new_path).unwrap();
        assert!(res.migrated.is_empty());
        assert!(res.warnings.is_empty());
        assert_eq!(
            res.enable,
            "systemctl --user daemon-reload && systemctl --user enable --now so.service"
        );

        // Both old unit and wants symlink present.
        let old_unit = home.join(LEGACY_SYSTEMD_UNIT);
        let old_wants = home.join(LEGACY_SYSTEMD_WANTS);
        std::fs::create_dir_all(old_unit.parent().unwrap()).unwrap();
        std::fs::create_dir_all(old_wants.parent().unwrap()).unwrap();
        std::fs::write(&old_unit, "[Unit]\n").unwrap();
        std::os::unix::fs::symlink(&old_unit, &old_wants).unwrap();

        let res = migrate_legacy_service(Platform::Linux, home, &new_path).unwrap();
        assert_eq!(res.migrated, vec![old_unit.clone(), old_wants.clone()]);
        assert!(res.warnings.is_empty());
        assert!(!old_unit.exists());
        assert!(old_wants.symlink_metadata().is_err());
        assert_eq!(
            res.enable,
            "systemctl --user stop superorchestrator.service; systemctl --user daemon-reload && systemctl --user enable --now so.service"
        );

        // Dangling wants symlink alone (old unit already missing) is still cleaned up.
        std::os::unix::fs::symlink(&old_unit, &old_wants).unwrap();
        let res = migrate_legacy_service(Platform::Linux, home, &new_path).unwrap();
        assert_eq!(res.migrated, vec![old_wants.clone()]);
        assert!(res.warnings.is_empty());
        assert!(old_wants.symlink_metadata().is_err());
        assert_eq!(
            res.enable,
            "systemctl --user stop superorchestrator.service; systemctl --user daemon-reload && systemctl --user enable --now so.service"
        );
    }

    #[test]
    fn migrate_legacy_service_linux_moves_dropin_dir_and_warns_on_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let new_path = home.join(SYSTEMD_UNIT);
        let old_dropin = home.join(LEGACY_SYSTEMD_DROPIN_DIR);
        let new_dropin = home.join(SYSTEMD_DROPIN_DIR);

        // Legacy drop-in dir present, target absent: moved and listed in migrated.
        std::fs::create_dir_all(&old_dropin).unwrap();
        std::fs::write(old_dropin.join("env.conf"), "[Service]\n").unwrap();
        let res = migrate_legacy_service(Platform::Linux, home, &new_path).unwrap();
        assert_eq!(res.migrated, vec![old_dropin.clone()]);
        assert!(res.removed_units.is_empty());
        assert_eq!(
            res.moved_dropin,
            Some((old_dropin.clone(), new_dropin.clone()))
        );
        assert!(res.warnings.is_empty());
        assert!(!old_dropin.exists());
        assert!(new_dropin.join("env.conf").exists());

        // Legacy drop-in dir present, target already exists: both left untouched and warning emitted.
        std::fs::create_dir_all(&old_dropin).unwrap();
        std::fs::write(old_dropin.join("legacy.conf"), "[Service]\n").unwrap();
        let res = migrate_legacy_service(Platform::Linux, home, &new_path).unwrap();
        assert!(res.migrated.is_empty());
        assert_eq!(res.warnings.len(), 1);
        assert!(
            res.warnings[0].contains("superorchestrator.service.d"),
            "{:?}",
            res.warnings
        );
        assert!(old_dropin.join("legacy.conf").exists());
        assert!(new_dropin.join("env.conf").exists());
    }

    #[test]
    fn migrate_legacy_service_macos_handles_fresh_and_legacy_plist() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let new_path = home.join(LAUNCHD_PLIST);

        // Fresh install: nothing migrated.
        let res = migrate_legacy_service(Platform::MacOs, home, &new_path).unwrap();
        assert!(res.migrated.is_empty());
        assert!(res.warnings.is_empty());
        assert_eq!(
            res.enable,
            format!("launchctl load -w {}", new_path.display())
        );

        // Legacy plist present: removed and bootout prefix added.
        let old_plist = home.join(LEGACY_LAUNCHD_PLIST);
        std::fs::create_dir_all(old_plist.parent().unwrap()).unwrap();
        std::fs::write(&old_plist, "<plist/>").unwrap();

        let res = migrate_legacy_service(Platform::MacOs, home, &new_path).unwrap();
        assert_eq!(res.migrated, vec![old_plist.clone()]);
        assert!(res.warnings.is_empty());
        assert!(!old_plist.exists());
        assert_eq!(
            res.enable,
            format!(
                "launchctl bootout gui/$(id -u)/dev.superorchestrator; launchctl load -w {}",
                new_path.display()
            )
        );
    }
}
