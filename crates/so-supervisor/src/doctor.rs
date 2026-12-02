//! Environment checks behind `doctor` and `GET /api/v1/doctor`: binaries, config, database,
//! socket, UI port and sign-ins, as data.

use std::io::Read;
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use schemars::JsonSchema;
use serde::Serialize;
use so_accounts::{HostEnv, SignIn, resolve_binary};
use so_core::{AccountFile, Config, Harness, Paths, Platform};
use so_store::Store;

const DEFAULT_TIMEOUT_MS: u64 = 5000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Check {
    pub name: String,
    pub status: Status,
    /// False only for `fail`.
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct DoctorReport {
    pub ok: bool,
    pub checks: Vec<Check>,
}

impl DoctorReport {
    pub fn failures(&self) -> usize {
        self.checks
            .iter()
            .filter(|c| c.status == Status::Fail)
            .count()
    }
}

#[derive(Default)]
struct Checks(Vec<Check>);

impl Checks {
    fn push(&mut self, status: Status, name: &str, detail: impl Into<String>) {
        self.0.push(Check {
            name: name.to_string(),
            status,
            ok: status != Status::Fail,
            detail: detail.into(),
        });
    }
    fn ok(&mut self, name: &str, detail: impl Into<String>) {
        self.push(Status::Ok, name, detail);
    }
    fn warn(&mut self, name: &str, detail: impl Into<String>) {
        self.push(Status::Warn, name, detail);
    }
    fn fail(&mut self, name: &str, detail: impl Into<String>) {
        self.push(Status::Fail, name, detail);
    }
}

/// Runs every check. Blocking: it runs `<harness> --version` and probes the UI port, so
/// call it from a blocking context.
pub fn run_checks(paths: &Paths, host: &HostEnv) -> DoctorReport {
    let mut c = Checks::default();
    let accounts = match AccountFile::list(paths) {
        Ok(a) => a,
        Err(e) => {
            c.fail("accounts", format!("accounts do not load: {e}"));
            Vec::new()
        }
    };

    check_binaries(&mut c, host, &accounts);
    let cfg = check_config(&mut c, paths);
    check_decider(&mut c, cfg.as_ref());
    check_instruction(&mut c, cfg.as_ref());
    check_levels(
        &mut c,
        cfg.as_ref(),
        so_router::Catalog::load(paths).ok().as_ref(),
        &accounts,
    );
    check_pass_env(&mut c, cfg.as_ref(), &accounts, &|n| {
        std::env::var_os(n).is_some()
    });
    check_db(&mut c, paths);
    let supervisor_up = check_socket(&mut c);
    check_ui_port(&mut c, cfg.as_ref(), supervisor_up);
    check_accounts(&mut c, host, &accounts);
    check_context_tools(&mut c, host, cfg.as_ref(), &accounts);
    check_disk(&mut c, paths, cfg.as_ref());
    let report = DoctorReport {
        ok: false,
        checks: c.0,
    };
    DoctorReport {
        ok: report.failures() == 0,
        ..report
    }
}

fn check_disk(c: &mut Checks, paths: &Paths, cfg: Option<&Config>) {
    let disk = cfg.map(|c| c.disk.clone()).unwrap_or_default();
    check_disk_with(c, &paths.config_dir, &disk, &crate::disk::free_bytes);
}

fn check_disk_with(
    c: &mut Checks,
    path: &std::path::Path,
    disk: &so_core::config::Disk,
    probe: &dyn Fn(&std::path::Path) -> std::io::Result<u64>,
) {
    match probe(path) {
        Ok(bytes) => {
            let gib = crate::disk::format_gib(bytes);
            let detail = format!("{gib} GiB free on {}", path.display());
            let b = u128::from(bytes);
            if b < crate::disk::gib_to_bytes(disk.min_free_gb) {
                c.fail("disk", detail);
            } else if b < crate::disk::gib_to_bytes(disk.warn_free_gb) {
                c.warn("disk", detail);
            } else {
                c.ok("disk", detail);
            }
        }
        Err(e) => c.warn(
            "disk",
            format!("could not check free space on {}: {e}", path.display()),
        ),
    }
}

/// The routing decider (it scores complexity; code picks the choice): the models in effect
/// (env > config > default), the fallback and whether a key is present. Environment variables
/// are read from this process, so a supervisor started with a different environment may
/// differ.
fn check_decider(c: &mut Checks, cfg: Option<&Config>) {
    let Some(cfg) = cfg else { return };
    use so_core::config::{Decider, OnUnreachable};
    use so_router::jev::process_env;

    let router = &cfg.router;
    let active = router.resolve_decider(process_env);
    let clef_models = router.clef.resolve_models(process_env);
    let clef_has_key = so_router::clef::resolve_credentials(&router.clef, process_env).is_some();
    let jev = &router.jev;
    let jev_models = jev.resolve_models(process_env);
    let jev_has_key = so_router::jev::resolve_key(jev, process_env).is_some();
    let policy = |setting| match setting {
        OnUnreachable::Error => "error",
        OnUnreachable::Heuristic => "heuristic",
    };
    let clef_model_detail = clef_models
        .as_ref()
        .map_or_else(|reason| (*reason).into(), |models| models.describe());
    let clef_key_status = if clef_has_key {
        "Cloudflare credentials available"
    } else {
        "Cloudflare credentials missing (CLOUDFLARE_ACCOUNT_ID and CLOUDFLARE_API_TOKEN or router.clef.key_file)"
    };
    let jev_key_status = if jev_has_key {
        "OpenRouter key available".into()
    } else {
        format!("no OpenRouter key ({} or router.jev.key_file)", jev.key_env)
    };
    let active_detail = active.map_or_else(str::to_string, |backend| {
        format!("active {}", backend.name())
    });
    let jev_label = if active == Ok(Decider::Clef) {
        "Jev fallback"
    } else {
        "Jev"
    };
    let detail = format!(
        "{active_detail}. Clef model {clef_model_detail}, {clef_key_status}, on_unreachable = {}. {jev_label} {}: {jev_key_status}, on_unreachable = {}. Read from this shell's environment.",
        policy(router.clef.on_unreachable),
        jev_models.describe(),
        policy(jev.on_unreachable),
    );
    let ready = match active {
        Ok(Decider::Clef) => clef_has_key && clef_models.is_ok(),
        Ok(Decider::Jev) => jev_has_key,
        Err(_) => false,
    };
    if ready {
        c.ok("router decider", detail);
    } else {
        c.warn("router decider", detail);
    }
}

/// A custom `router.instruction` that still reads like the old "choose a choice" question.
fn check_instruction(c: &mut Checks, cfg: Option<&Config>) {
    let Some(cfg) = cfg else { return };
    let text = cfg.router.instruction.to_lowercase();
    if cfg.router.instruction != so_core::config::DEFAULT_ROUTER_INSTRUCTION
        && (text.contains("eligible choice") || text.contains("choose"))
    {
        c.warn(
            "router instruction",
            "router.instruction looks written for the old choice question; the decider now rates complexity — reset it or rewrite it",
        );
    }
}

/// Levels with nothing to route to: a level whose models all lack an enabled account of their
/// harness, a listed model the catalog does not know (the catalog is discovery only, so this is
/// a warning), and a `tier` that `models` makes moot. Account headroom is not checked: it
/// changes by the minute.
fn check_levels(
    c: &mut Checks,
    cfg: Option<&Config>,
    catalog: Option<&so_router::Catalog>,
    accounts: &[AccountFile],
) {
    let Some(cfg) = cfg else { return };
    if cfg.choices().is_empty() {
        c.warn(
            "levels",
            "no level lists a model, so nothing can be routed: add models = [\"harness/model/effort\"] to a level (docs/guide/routing.md)",
        );
        return;
    }
    let mut problems = Vec::new();
    for l in &cfg.router.levels {
        if l.models.is_empty() {
            continue;
        }
        if !l
            .models
            .iter()
            .any(|m| accounts.iter().any(|a| a.enabled && a.harness == m.harness))
        {
            problems.push(format!("level {}: no model has an enabled account", l.name));
        }
        if l.tier.is_some() {
            problems.push(format!(
                "level {}: `tier` is ignored because `models` is not empty",
                l.name
            ));
        }
    }
    if let Some(catalog) = catalog {
        for m in cfg.choices() {
            if !catalog.contains(m.harness, &m.model) {
                problems.push(format!("model {} is not in the model catalog", m.id()));
            }
        }
    }
    if problems.is_empty() {
        let n = cfg
            .router
            .levels
            .iter()
            .filter(|l| !l.models.is_empty())
            .count();
        c.ok("levels", format!("{n} level(s) with models checked"));
    } else {
        c.warn("levels", problems.join("; "));
    }
}

/// Secret-bearing variables that harnesses commonly need but the child-environment
/// allowlist (`so_core::child_env`) drops unless they are named in `pass_env`. Keep this
/// list to names that allowlist does not inherit.
const COMMON_PASS_ENV: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "OPENROUTER_API_KEY",
    "ANTHROPIC_BASE_URL",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "NODE_EXTRA_CA_CERTS",
    "SSH_AUTH_SOCK",
    "GH_TOKEN",
    "GITHUB_TOKEN",
];

/// Warns about common secret variables set in the supervisor's environment that no
/// `pass_env` lists, so harness runs will not see them. Prints names only, never values.
fn check_pass_env(
    c: &mut Checks,
    cfg: Option<&Config>,
    accounts: &[AccountFile],
    is_set: &dyn Fn(&str) -> bool,
) {
    let listed = |name: &str| {
        cfg.is_some_and(|cfg| cfg.accounts.pass_env.iter().any(|n| n == name))
            || accounts
                .iter()
                .any(|a| a.pass_env.iter().any(|n| n == name))
    };
    let missing: Vec<&str> = COMMON_PASS_ENV
        .iter()
        .copied()
        .filter(|n| is_set(n) && !listed(n))
        .collect();
    if !missing.is_empty() {
        c.warn(
            "pass_env",
            format!(
                "set in the supervisor environment but not passed to harness runs: {}. \
                 Harness processes start with an allowlisted environment; if a run needs \
                 one, add its name to `accounts.pass_env` in config.toml or to an account's \
                 `pass_env` (see docs/guide/troubleshooting.md)",
                missing.join(", ")
            ),
        );
    }
}

/// `--version` timeout; `SO_DOCTOR_TIMEOUT_MS` (or `SUPERORCHESTRATOR_DOCTOR_TIMEOUT_MS`)
/// overrides the 5 s default.
fn version_timeout() -> Duration {
    let ms = so_core::env::get("DOCTOR_TIMEOUT_MS")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .unwrap_or(DEFAULT_TIMEOUT_MS);
    Duration::from_millis(ms)
}

fn human_duration(d: Duration) -> String {
    let ms = d.as_millis();
    if ms.is_multiple_of(1000) {
        format!("{}s", ms / 1000)
    } else {
        format!("{ms}ms")
    }
}

/// Runs `<bin> --version`, killing it after `timeout`. Returns the first output line.
fn version_of(bin: &std::path::Path, timeout: Duration) -> Result<String, String> {
    let mut command = Command::new(bin);
    so_core::child_env::isolate(&mut command, &[]);
    let mut child = command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut out = String::new();
                if let Some(mut so) = child.stdout.take() {
                    let _ = so.read_to_string(&mut out);
                }
                let line = out.lines().next().unwrap_or("").trim().to_string();
                return if status.success() {
                    Ok(line)
                } else {
                    Err(format!("`--version` exited with {status}"))
                };
            }
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "`--version` timed out after {}",
                    human_duration(timeout)
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => return Err(e.to_string()),
        }
    }
}

fn socket_answers(path: &std::path::Path) -> bool {
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

fn check_harness_version(harness: Harness, version: &str) -> Option<String> {
    if harness != Harness::Opencode {
        return None;
    }
    let token = version.split_whitespace().find(|tok| {
        tok.trim_start_matches('v')
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit())
    })?;
    let ver = token.trim_start_matches('v');
    let major = ver.split('.').next()?.parse::<u64>().ok()?;
    (major < 2).then(|| format!("opencode v2 or later is required, found {ver}"))
}

fn check_binaries(c: &mut Checks, host: &HostEnv, accounts: &[AccountFile]) {
    let timeout = version_timeout();
    for h in [
        Harness::Codex,
        Harness::Agy,
        Harness::Opencode,
        Harness::Claude,
    ] {
        let name = h.as_str();
        let needed = accounts.iter().any(|a| a.enabled && a.harness == h);
        match resolve_binary(name, host.path_var.as_deref()) {
            Ok(path) => match version_of(&path, timeout) {
                Ok(v) => match check_harness_version(h, &v) {
                    Some(msg) if needed => c.fail(name, format!("{} {msg}", path.display())),
                    Some(msg) => c.warn(name, format!("{} {msg}", path.display())),
                    None => c.ok(name, format!("{} ({v})", path.display())),
                },
                Err(e) if needed => c.fail(name, format!("{} {e}", path.display())),
                Err(e) => c.warn(name, format!("{} {e}", path.display())),
            },
            Err(_) if needed => c.fail(name, "not on PATH, but an enabled account uses it"),
            Err(_) => c.warn(name, "not on PATH (no enabled account needs it)"),
        }
    }
    if host.platform == Platform::Linux {
        match resolve_binary("bwrap", host.path_var.as_deref()) {
            Ok(p) => c.ok("bwrap", p.display().to_string()),
            Err(_) => c.warn(
                "bwrap",
                "not on PATH (optional: agy runs are launched without --die-with-parent)",
            ),
        }
    }
}

fn check_config(c: &mut Checks, paths: &Paths) -> Option<Config> {
    if !paths.config_dir.is_dir() {
        c.fail(
            "config dir",
            format!(
                "{} does not exist; run `so init`",
                paths.config_dir.display()
            ),
        );
        return None;
    }
    c.ok("config dir", paths.config_dir.display().to_string());
    match Config::load(paths) {
        Ok(cfg) => {
            if paths.config_toml().exists() {
                c.ok("config.toml", "loads");
            } else {
                c.warn("config.toml", "missing; using defaults (run `so init`)");
            }
            Some(cfg)
        }
        Err(e) => {
            c.fail("config.toml", format!("does not load: {e}"));
            None
        }
    }
}

fn check_db(c: &mut Checks, paths: &Paths) {
    let db = paths.state_db();
    if !db.exists() {
        c.warn("state.db", "not created yet (created on first use)");
        return;
    }
    match Store::open(&db) {
        Ok(_) => c.ok("state.db", format!("opens: {}", db.display())),
        Err(e) => c.fail("state.db", format!("does not open: {e}")),
    }
}

fn check_socket(c: &mut Checks) -> bool {
    let path = match Paths::client_socket_path() {
        Ok(p) => p,
        Err(e) => {
            c.fail("socket", e.to_string());
            return false;
        }
    };
    if socket_answers(&path) {
        c.ok("supervisor", format!("answers on {}", path.display()));
        true
    } else if path.exists() {
        c.warn(
            "supervisor",
            format!("stale socket {} (not answering)", path.display()),
        );
        false
    } else {
        c.warn(
            "supervisor",
            format!("not running (socket {}; starts on demand)", path.display()),
        );
        false
    }
}

fn check_ui_port(c: &mut Checks, cfg: Option<&Config>, supervisor_up: bool) {
    let default = Config::default();
    let ui = &cfg.unwrap_or(&default).ui;
    match TcpListener::bind((ui.bind.as_str(), ui.port)) {
        Ok(_) => c.ok("ui port", format!("{} is free", ui.port)),
        Err(_) if supervisor_up => {
            c.ok(
                "ui port",
                format!("{} is in use (by the supervisor)", ui.port),
            );
        }
        Err(_) => c.warn(
            "ui port",
            format!("{} is in use by another process", ui.port),
        ),
    }
}

fn check_accounts(c: &mut Checks, host: &HostEnv, accounts: &[AccountFile]) {
    for a in accounts {
        let name = format!("account {}", a.name);
        match so_accounts::sign_in_state(a, host) {
            Ok(SignIn::SignedIn) => c.ok(&name, "signed in"),
            Ok(SignIn::SignedOut) => c.warn(&name, "signed out"),
            Ok(SignIn::Unknown) => c.ok(&name, "sign-in state unknown"),
            Err(e) => c.fail(&name, e.to_string()),
        }
    }
    if host.platform == Platform::MacOs {
        let n = accounts
            .iter()
            .filter(|a| a.enabled && a.harness == Harness::Agy)
            .count();
        if n > 1 {
            c.fail(
                "agy accounts",
                format!(
                    "macOS allows one enabled agy account (it uses the real ~/.gemini); {n} are enabled"
                ),
            );
        } else {
            c.ok("agy accounts", "macOS single-account rule holds");
        }
    }
}

fn check_context_tools(
    c: &mut Checks,
    host: &HostEnv,
    cfg: Option<&Config>,
    accounts: &[AccountFile],
) {
    use so_accounts::tooling::{ToolState, check_account};
    use so_core::config::{ContextTools, ContextToolsMode};

    let ct = cfg.map_or_else(ContextTools::default, |c| c.context_tools.clone());
    if ct.mode == ContextToolsMode::Off {
        c.ok("context tools", "off");
        return;
    }

    for a in accounts {
        let name = format!("context tools {}", a.name);
        let status = check_account(a, host, &ct);
        let ready = matches!(status.tokimi, ToolState::Ok | ToolState::Unmanaged)
            && matches!(status.otherskill, ToolState::Ok | ToolState::Unmanaged);
        if ready {
            c.ok(&name, status.to_string());
        } else {
            let detail = format!("{status} (fix: so account tools {} --apply)", a.name);
            match ct.mode {
                ContextToolsMode::Auto => c.warn(&name, detail),
                ContextToolsMode::Require => c.fail(&name, detail),
                ContextToolsMode::Off => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(pass_env: &[&str]) -> AccountFile {
        let mut a =
            AccountFile::new("codex-acc2", Harness::Codex, "~/.codex-acc2", "codex").unwrap();
        a.pass_env = pass_env.iter().map(|n| n.to_string()).collect();
        a
    }

    fn detail(c: &Checks) -> Option<&str> {
        c.0.iter()
            .find(|x| x.name == "pass_env" && x.status == Status::Warn)
            .map(|x| x.detail.as_str())
    }

    #[test]
    fn warns_for_unlisted_secret_names_without_values() {
        let set = |n: &str| matches!(n, "OPENAI_API_KEY" | "GH_TOKEN" | "SSH_AUTH_SOCK" | "HOME");
        let mut cfg = Config::default();
        cfg.accounts.pass_env = vec!["GH_TOKEN".into()];
        let accounts = [account(&["SSH_AUTH_SOCK"])];
        let mut c = Checks::default();
        check_pass_env(&mut c, Some(&cfg), &accounts, &set);
        let d = detail(&c).expect("warning");
        let names = d
            .split("runs: ")
            .nth(1)
            .and_then(|r| r.split(". ").next())
            .unwrap();
        assert_eq!(names, "OPENAI_API_KEY", "{d}");
    }

    #[test]
    fn instruction_written_for_the_old_question_warns() {
        let mut cfg = Config::default();
        let run = |cfg: &Config| {
            let mut c = Checks::default();
            check_instruction(&mut c, Some(cfg));
            c.0.len()
        };
        assert_eq!(run(&cfg), 0);
        cfg.router.instruction = "Choose the best eligible choice for the task.".into();
        assert_eq!(run(&cfg), 1);
        cfg.router.instruction = "Rate how hard the task is.".into();
        assert_eq!(run(&cfg), 0);
    }

    fn account_of(harness: Harness, enabled: bool) -> AccountFile {
        let mut a = account(&[]);
        a.name = format!("{harness}-acct");
        a.harness = harness;
        a.enabled = enabled;
        a
    }

    fn levels_detail(cfg: &Config, accounts: &[AccountFile]) -> (Status, String) {
        let mut c = Checks::default();
        let catalog = so_router::Catalog::default();
        check_levels(&mut c, Some(cfg), Some(&catalog), accounts);
        let x = c.0.into_iter().find(|x| x.name == "levels").unwrap();
        (x.status, x.detail)
    }

    fn level_listing(models: &[&str]) -> Config {
        let mut cfg = Config::default();
        let mut l = cfg.router.levels[0].clone();
        l.tier = None;
        l.models = models.iter().map(|m| m.parse().unwrap()).collect();
        cfg.router.levels = vec![l];
        cfg
    }

    #[test]
    fn default_config_with_tier_only_levels_warns_that_nothing_can_be_routed() {
        let (st, d) = levels_detail(&Config::default(), &[account_of(Harness::Codex, true)]);
        assert_eq!(st, Status::Warn);
        assert_eq!(
            d,
            "no level lists a model, so nothing can be routed: add models = [\"harness/model/effort\"] to a level (docs/guide/routing.md)"
        );
    }

    #[test]
    fn level_without_an_enabled_account_for_any_model_warns() {
        let cfg = level_listing(&["agy/m", "codex/gpt-6.1-sol/high"]);
        let (st, d) = levels_detail(&cfg, &[account_of(Harness::Agy, false)]);
        assert_eq!(st, Status::Warn);
        assert!(
            d.contains("level low: no model has an enabled account"),
            "{d}"
        );
        let (_, d) = levels_detail(&cfg, &[account_of(Harness::Codex, true)]);
        assert!(!d.contains("no model has an enabled account"), "{d}");
    }

    #[test]
    fn models_missing_from_the_catalog_are_named_and_tier_is_noted() {
        let mut cfg = level_listing(&["agy/not-a-real-model"]);
        cfg.router.levels[0].tier = Some(so_core::config::LevelTier::Fast);
        let (st, d) = levels_detail(&cfg, &[account_of(Harness::Agy, true)]);
        assert_eq!(st, Status::Warn);
        assert!(
            d.contains("model agy/not-a-real-model is not in the model catalog"),
            "{d}"
        );
        assert!(d.contains("`tier` is ignored"), "{d}");
    }

    #[test]
    fn silent_when_everything_set_is_listed_or_nothing_is_set() {
        let mut c = Checks::default();
        check_pass_env(&mut c, None, &[], &|_| false);
        assert!(c.0.is_empty());
        let accounts = [account(&["GITHUB_TOKEN"])];
        check_pass_env(&mut c, None, &accounts, &|n| n == "GITHUB_TOKEN");
        assert!(c.0.is_empty());
    }

    #[test]
    fn context_tools_per_account_status_by_mode() {
        let dir = tempfile::tempdir().unwrap();
        let host = HostEnv {
            home: dir.path().to_path_buf(),
            path_var: Some(String::new()),
            platform: Platform::Linux,
        };
        let acc_home = dir.path().join(".codex-acc2");
        std::fs::create_dir_all(&acc_home).unwrap();
        let acc = AccountFile::new(
            "codex-acc2",
            Harness::Codex,
            &acc_home.to_string_lossy(),
            "codex",
        )
        .unwrap();

        // Off -> single ok line "context tools" = "off"
        let mut off_cfg = Config::default();
        off_cfg.context_tools.mode = so_core::config::ContextToolsMode::Off;
        let mut c = Checks::default();
        check_context_tools(&mut c, &host, Some(&off_cfg), std::slice::from_ref(&acc));
        assert_eq!(c.0.len(), 1);
        assert_eq!(c.0[0].name, "context tools");
        assert_eq!(c.0[0].status, Status::Ok);
        assert_eq!(c.0[0].detail, "off");

        // Auto with NotFound -> Warn with fix hint
        let mut auto_cfg = Config::default();
        auto_cfg.context_tools.mode = so_core::config::ContextToolsMode::Auto;
        let mut c = Checks::default();
        check_context_tools(&mut c, &host, Some(&auto_cfg), std::slice::from_ref(&acc));
        assert_eq!(c.0.len(), 1);
        assert_eq!(c.0[0].name, "context tools codex-acc2");
        assert_eq!(c.0[0].status, Status::Warn);
        assert!(
            c.0[0]
                .detail
                .contains("(fix: so account tools codex-acc2 --apply)"),
            "{}",
            c.0[0].detail
        );

        // Require with NotFound -> Fail with fix hint
        let mut req_cfg = Config::default();
        req_cfg.context_tools.mode = so_core::config::ContextToolsMode::Require;
        let mut c = Checks::default();
        check_context_tools(&mut c, &host, Some(&req_cfg), std::slice::from_ref(&acc));
        assert_eq!(c.0.len(), 1);
        assert_eq!(c.0[0].name, "context tools codex-acc2");
        assert_eq!(c.0[0].status, Status::Fail);
        assert!(
            c.0[0]
                .detail
                .contains("(fix: so account tools codex-acc2 --apply)"),
            "{}",
            c.0[0].detail
        );

        // Owner default home -> Unmanaged -> Ok
        let default_acc = AccountFile::new(
            "codex-default",
            Harness::Codex,
            &dir.path().join(".codex").to_string_lossy(),
            "codex",
        )
        .unwrap();
        let mut c = Checks::default();
        check_context_tools(&mut c, &host, Some(&req_cfg), &[default_acc]);
        assert_eq!(c.0.len(), 1);
        assert_eq!(c.0[0].name, "context tools codex-default");
        assert_eq!(c.0[0].status, Status::Ok);
        assert!(c.0[0].detail.contains("unmanaged"), "{}", c.0[0].detail);
    }

    #[test]
    fn opencode_version_requires_v2_or_later() {
        for v1 in ["opencode 1.18.35", "opencode v1.0.0", "1.2.3"] {
            let msg = check_harness_version(Harness::Opencode, v1).unwrap();
            assert!(
                msg.starts_with("opencode v2 or later is required, found "),
                "{msg}"
            );
        }
        assert_eq!(
            check_harness_version(Harness::Opencode, "opencode 1.18.35").as_deref(),
            Some("opencode v2 or later is required, found 1.18.35")
        );
        for ok in ["opencode v2.4.2", "2.4.2", "opencode v3.0.0"] {
            assert_eq!(check_harness_version(Harness::Opencode, ok), None, "{ok}");
        }
        for unparsable in ["opencode dev", "unknown", ""] {
            assert_eq!(
                check_harness_version(Harness::Opencode, unparsable),
                None,
                "{unparsable}"
            );
        }
        assert_eq!(check_harness_version(Harness::Codex, "codex 1.0.0"), None);
    }

    #[test]
    fn disk_check_classifies_ok_warn_and_fail() {
        let disk = so_core::config::Disk {
            warn_free_gb: 10,
            min_free_gb: 2,
        };
        let path = std::path::Path::new("/var/lib/so");
        let gib = 1024_u64 * 1024 * 1024;

        let mut c = Checks::default();
        check_disk_with(&mut c, path, &disk, &|_| Ok(15 * gib));
        assert_eq!(c.0.len(), 1);
        assert_eq!(c.0[0].name, "disk");
        assert_eq!(c.0[0].status, Status::Ok);
        assert!(c.0[0].detail.contains("15.0 GiB"), "{}", c.0[0].detail);
        assert!(c.0[0].detail.contains("/var/lib/so"), "{}", c.0[0].detail);

        let mut c = Checks::default();
        check_disk_with(&mut c, path, &disk, &|_| Ok(5 * gib));
        assert_eq!(c.0[0].status, Status::Warn);

        let mut c = Checks::default();
        check_disk_with(&mut c, path, &disk, &|_| Ok(gib));
        assert_eq!(c.0[0].status, Status::Fail);
    }
}
