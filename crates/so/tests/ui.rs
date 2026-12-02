#![allow(clippy::unwrap_used)]
mod common;

use std::os::unix::fs::PermissionsExt;

use common::Env;

#[test]
fn install_service_writes_a_unit_and_enables_the_ui_in_config() {
    let e = Env::new();
    e.init();
    let test_path = format!("{}:/custom/tool/bin:/usr/bin:/bin", e.bin.display());
    let out = e
        .cmd()
        .env("PATH", &test_path)
        .args(["ui", "--install-service", "--port", "7999"])
        .assert()
        .success();
    let text = common::stdout(&out);
    assert!(
        text.contains(&test_path) && text.contains("so ui --install-service"),
        "{text}"
    );
    if cfg!(target_os = "macos") {
        assert!(
            text.contains("launchctl load -w") && text.contains("dev.so.plist"),
            "{text}"
        );
    } else {
        assert!(
            text.contains(
                "systemctl --user daemon-reload && systemctl --user enable --now so.service"
            ),
            "{text}"
        );
        assert!(
            !text.contains("superorchestrator"),
            "fresh install should not mention legacy unit: {text}"
        );
    }
    let unit = if cfg!(target_os = "macos") {
        e.home.join("Library/LaunchAgents/dev.so.plist")
    } else {
        e.home.join(".config/systemd/user/so.service")
    };
    let body = std::fs::read_to_string(&unit).unwrap();
    if cfg!(target_os = "macos") {
        assert!(body.contains("<string>dev.so</string>"), "{body}");
        assert!(
            body.contains("<key>EnvironmentVariables</key>")
                && body.contains(&format!("<string>{test_path}</string>")),
            "{body}"
        );
    } else {
        assert!(
            body.contains("Description=SO supervisor and web UI"),
            "{body}"
        );
        assert!(
            body.contains(&format!("Environment=PATH={test_path}")),
            "{body}"
        );
        let env_pos = body.find("Environment=PATH=").unwrap();
        let env_file_line = format!("EnvironmentFile=-{}/supervisor.env", e.cfg.display());
        let env_file_pos = body
            .find(&env_file_line)
            .unwrap_or_else(|| panic!("missing {env_file_line} in:\n{body}"));
        assert!(
            env_file_pos > env_pos,
            "EnvironmentFile must come after Environment=PATH in:\n{body}"
        );
    }
    assert!(
        body.contains("daemon") && body.contains("--foreground"),
        "{body}"
    );
    assert!(body.contains(&*e.cfg.to_string_lossy()));
    let cfg = std::fs::read_to_string(e.cfg.join("config.toml")).unwrap();
    assert!(
        cfg.contains("enabled = true") && cfg.contains("port = 7999"),
        "{cfg}"
    );
}

#[test]
fn install_service_migrates_legacy_unit() {
    let e = Env::new();
    e.init();
    let old_unit = if cfg!(target_os = "macos") {
        let p = e
            .home
            .join("Library/LaunchAgents/dev.superorchestrator.plist");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "<plist/>").unwrap();
        p
    } else {
        let p = e
            .home
            .join(".config/systemd/user/superorchestrator.service");
        let wants = e
            .home
            .join(".config/systemd/user/default.target.wants/superorchestrator.service");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::create_dir_all(wants.parent().unwrap()).unwrap();
        std::fs::write(&p, "[Unit]\n").unwrap();
        std::os::unix::fs::symlink(&p, &wants).unwrap();
        p
    };

    let out = e.cmd().args(["ui", "--install-service"]).assert().success();
    let text = common::stdout(&out);
    assert!(!old_unit.exists(), "legacy unit should be removed");
    if cfg!(target_os = "macos") {
        let new_unit = e.home.join("Library/LaunchAgents/dev.so.plist");
        assert!(new_unit.exists(), "new plist should exist");
        assert!(
            text.contains(
                "launchctl bootout gui/$(id -u)/dev.superorchestrator; launchctl load -w"
            ),
            "{text}"
        );
        assert!(text.contains("dev.so.plist"), "{text}");
    } else {
        let old_wants = e
            .home
            .join(".config/systemd/user/default.target.wants/superorchestrator.service");
        assert!(
            old_wants.symlink_metadata().is_err(),
            "legacy wants symlink should be removed"
        );
        let new_unit = e.home.join(".config/systemd/user/so.service");
        assert!(new_unit.exists(), "new unit should exist");
        assert!(
            text.contains("systemctl --user stop superorchestrator.service; systemctl --user daemon-reload && systemctl --user enable --now so.service"),
            "{text}"
        );
        assert!(
            text.contains("removed") && text.contains("stop"),
            "output should explain old unit was removed and must be stopped: {text}"
        );
    }

    // Re-running with --json when no legacy unit remains reports an empty migrated array.
    let out_clean = e
        .cmd()
        .args(["--json", "ui", "--install-service"])
        .assert()
        .success();
    let v_clean: serde_json::Value = serde_json::from_str(&common::stdout(&out_clean)).unwrap();
    assert_eq!(v_clean["migrated"], serde_json::json!([]));

    // Re-creating the legacy unit and running with --json reports it in migrated.
    std::fs::write(&old_unit, "legacy").unwrap();
    let out_mig = e
        .cmd()
        .args(["--json", "ui", "--install-service"])
        .assert()
        .success();
    let v_mig: serde_json::Value = serde_json::from_str(&common::stdout(&out_mig)).unwrap();
    assert_eq!(
        v_mig["migrated"],
        serde_json::json!([old_unit.to_string_lossy()])
    );
}

#[test]
fn ui_command_starts_the_server_inside_the_supervisor() {
    let e = Env::new();
    // The socket directory must be private.
    std::fs::set_permissions(e.tmp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    e.init();
    for opener in ["xdg-open", "open"] {
        e.script(opener, "printf '%s' \"$1\" > \"$HOME/browser-url\"");
    }
    let out = e
        .cmd()
        .env("DISPLAY", ":test")
        .args(["--json", "ui", "--no-open", "--port", "0"])
        .assert()
        .success();
    let v: serde_json::Value = serde_json::from_str(&common::stdout(&out)).unwrap();
    let url = v["url"].as_str().unwrap();
    assert!(
        !e.home.join("browser-url").exists(),
        "--no-open never launches an opener"
    );
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    let token_path = e.cfg.join("ui-token");
    let token = std::fs::read_to_string(&token_path).unwrap();
    assert_eq!(token.len(), 64);
    assert_eq!(
        std::fs::metadata(&token_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(
        !url.contains(&token),
        "CLI URL must not expose the persistent token"
    );
    assert!(url.contains("/token#token="));
    // A second call reports the running server.
    let out = e
        .cmd()
        .env("DISPLAY", ":test")
        .args(["--json", "ui"])
        .assert()
        .success();
    let v2: serde_json::Value = serde_json::from_str(&common::stdout(&out)).unwrap();
    assert_eq!(v2["already_running"], true);
    assert_ne!(
        v2["url"], v["url"],
        "each CLI call mints a fresh single-use code"
    );
    assert!(!v2["url"].as_str().unwrap().contains(&token));
    assert_eq!(std::fs::read_to_string(token_path).unwrap(), token);
    assert_eq!(
        v2["url"].as_str().unwrap().split("/token#").next(),
        url.split("/token#").next()
    );
    for _ in 0..500 {
        if std::fs::read_to_string(e.home.join("browser-url"))
            .ok()
            .as_deref()
            == v2["url"].as_str()
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let opened = std::fs::read_to_string(e.home.join("browser-url")).unwrap();
    assert_eq!(opened, v2["url"].as_str().unwrap());
    assert!(
        !opened.contains(&token),
        "opener argv never carries the long-lived token"
    );
    // Stop the supervisor this test started.
    let st = e.cmd().args(["--json", "status"]).assert().success();
    let st: serde_json::Value = serde_json::from_str(&common::stdout(&st)).unwrap();
    let pid = st["supervisor"]["pid"].as_u64().unwrap();
    std::process::Command::new("kill")
        .arg(pid.to_string())
        .status()
        .unwrap();
}
