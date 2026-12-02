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

pub fn systemd_unit(argv: &[String], path: Option<&str>) -> String {
    let exec = argv
        .iter()
        .map(|a| quote_systemd(a))
        .collect::<Vec<_>>()
        .join(" ");
    let env_line = match path.filter(|p| !p.is_empty()) {
        Some(p) => format!("Environment={}\n", quote_systemd(&format!("PATH={p}"))),
        None => String::new(),
    };
    format!(
        "[Unit]\nDescription=SO supervisor and web UI\nAfter=network.target\n\n\
         [Service]\n{env_line}ExecStart={exec}\nRestart=always\nRestartSec=5\n\n\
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

/// Removes any legacy service files for `platform` under `home` and returns the
/// removed paths together with the enable command referencing `new_service_path`.
fn migrate_legacy_service(
    platform: Platform,
    home: &Path,
    new_service_path: &Path,
) -> Result<(Vec<PathBuf>, String)> {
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
    for old in legacy_paths {
        if remove_if_exists(&old)? {
            migrated.push(old);
        }
    }

    let enable = if migrated.is_empty() {
        base_enable
    } else {
        format!("{stop_prefix}{base_enable}")
    };
    Ok((migrated, enable))
}

fn install_service(ctx: &Ctx, args: &UiArgs) -> Result<()> {
    let host = ctx.host()?;
    let exe = std::env::current_exe().context("could not find this executable")?;
    let argv = service_argv(&exe, &ctx.paths.config_dir);
    let path_env = std::env::var_os("PATH")
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|p| !p.is_empty());
    let (path, text): (PathBuf, String) = match host.platform {
        Platform::Linux => (
            host.home.join(SYSTEMD_UNIT),
            systemd_unit(&argv, path_env.as_deref()),
        ),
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

    let (migrated, enable) = migrate_legacy_service(host.platform, &host.home, &path)?;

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
        &json!({"ok": true, "service": path, "enable": enable, "migrated": migrated}),
        |w| {
            for old in &migrated {
                writeln!(
                    w,
                    "removed legacy unit {} (stop the running legacy service with the command below)",
                    old.display()
                )?;
            }
            writeln!(w, "wrote {}", path.display())?;
            if let Some(p) = &path_env {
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
            writeln!(w, "enable it with:\n  {enable}")
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_and_plist_run_the_foreground_daemon() {
        let argv = service_argv(Path::new("/opt/my app/so"), Path::new("/home/u/.config/so"));
        let unit = systemd_unit(&argv, None);
        assert!(unit.contains("Description=SO supervisor and web UI"));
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

        let unit = systemd_unit(&argv, Some("/opt/my tools/bin:/usr/100%/bin:/usr/bin"));
        assert!(
            unit.contains("Environment=\"PATH=/opt/my tools/bin:/usr/100%%/bin:/usr/bin\"\n"),
            "{unit}"
        );
        assert!(!systemd_unit(&argv, Some("")).contains("Environment="));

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
        let (migrated, enable) = migrate_legacy_service(Platform::Linux, home, &new_path).unwrap();
        assert!(migrated.is_empty());
        assert_eq!(
            enable,
            "systemctl --user daemon-reload && systemctl --user enable --now so.service"
        );

        // Both old unit and wants symlink present.
        let old_unit = home.join(LEGACY_SYSTEMD_UNIT);
        let old_wants = home.join(LEGACY_SYSTEMD_WANTS);
        std::fs::create_dir_all(old_unit.parent().unwrap()).unwrap();
        std::fs::create_dir_all(old_wants.parent().unwrap()).unwrap();
        std::fs::write(&old_unit, "[Unit]\n").unwrap();
        std::os::unix::fs::symlink(&old_unit, &old_wants).unwrap();

        let (migrated, enable) = migrate_legacy_service(Platform::Linux, home, &new_path).unwrap();
        assert_eq!(migrated, vec![old_unit.clone(), old_wants.clone()]);
        assert!(!old_unit.exists());
        assert!(old_wants.symlink_metadata().is_err());
        assert_eq!(
            enable,
            "systemctl --user stop superorchestrator.service; systemctl --user daemon-reload && systemctl --user enable --now so.service"
        );

        // Dangling wants symlink alone (old unit already missing) is still cleaned up.
        std::os::unix::fs::symlink(&old_unit, &old_wants).unwrap();
        let (migrated, enable) = migrate_legacy_service(Platform::Linux, home, &new_path).unwrap();
        assert_eq!(migrated, vec![old_wants.clone()]);
        assert!(old_wants.symlink_metadata().is_err());
        assert_eq!(
            enable,
            "systemctl --user stop superorchestrator.service; systemctl --user daemon-reload && systemctl --user enable --now so.service"
        );
    }

    #[test]
    fn migrate_legacy_service_macos_handles_fresh_and_legacy_plist() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let new_path = home.join(LAUNCHD_PLIST);

        // Fresh install: nothing migrated.
        let (migrated, enable) = migrate_legacy_service(Platform::MacOs, home, &new_path).unwrap();
        assert!(migrated.is_empty());
        assert_eq!(enable, format!("launchctl load -w {}", new_path.display()));

        // Legacy plist present: removed and bootout prefix added.
        let old_plist = home.join(LEGACY_LAUNCHD_PLIST);
        std::fs::create_dir_all(old_plist.parent().unwrap()).unwrap();
        std::fs::write(&old_plist, "<plist/>").unwrap();

        let (migrated, enable) = migrate_legacy_service(Platform::MacOs, home, &new_path).unwrap();
        assert_eq!(migrated, vec![old_plist.clone()]);
        assert!(!old_plist.exists());
        assert_eq!(
            enable,
            format!(
                "launchctl bootout gui/$(id -u)/dev.superorchestrator; launchctl load -w {}",
                new_path.display()
            )
        );
    }
}
