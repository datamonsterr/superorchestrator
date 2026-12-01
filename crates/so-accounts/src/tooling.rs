//! Idempotent JSON hook writers and per-harness prepare/check for context tools
//! (tokimi and OtherSkill).

use std::fmt;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use so_core::config::ContextTools;
use so_core::{AccountFile, Harness};

use crate::env::{claude_default_home, opencode_default_home, resolve_binary};
use crate::error::{AccountsError, Result};
use crate::host::{HostEnv, same_path};

/// Ensures a single command hook entry containing `marker` exists under
/// `hooks.<event>` in the claude `settings.json` / codex `hooks.json` shape.
///
/// Removes every other hook command containing `marker` across all events
/// (dropping wrapper groups left with no hooks). Returns `true` when the file
/// changed.
pub fn ensure_command_hook(
    file: &Path,
    event: &str,
    matcher: Option<&str>,
    command: &str,
    marker: &str,
    timeout: u64,
    extra: &[(&str, Value)],
) -> Result<bool> {
    let (mut root, existed) = read_json_object(file)?;
    let before = root.clone();

    let desired_cmd = build_command_entry(command, timeout, extra);
    let hooks_map = ensure_object_field(&mut root, "hooks", file)?;
    let mut placed = false;

    for (ev_name, ev_val) in hooks_map.iter_mut() {
        let Some(arr) = ev_val.as_array_mut() else {
            continue;
        };
        let in_target = ev_name == event;
        let desired = in_target.then_some((matcher, &desired_cmd));
        retain_cleaned_groups(arr, marker, desired, &mut placed, false);
    }

    if !placed {
        let arr = ensure_array_field(hooks_map, event, file)?;
        arr.push(build_wrapper_group(matcher, desired_cmd));
    }

    write_if_changed(file, existed, &before, &root)
}

/// Ensures a single command hook entry containing `marker` exists under
/// `<owner>.<event>` in the agy `hooks.json` shape.
///
/// Without `matcher`, the event entry is `{"type":"command","command":"...","timeout":N}`.
/// With `matcher`, it is `{"matcher":"...","hooks":[{"type":"command","command":"...","timeout":N}]}`.
/// Removes every other hook command containing `marker` across all events and
/// owners (dropping wrapper groups left with no hooks). Returns `true` when
/// the file changed.
pub fn ensure_agy_hook(
    file: &Path,
    owner: &str,
    event: &str,
    matcher: Option<&str>,
    command: &str,
    marker: &str,
    timeout: u64,
) -> Result<bool> {
    let (mut root, existed) = read_json_object(file)?;
    let before = root.clone();

    let desired_cmd = build_command_entry(command, timeout, &[]);
    let mut placed = false;

    for (top_key, top_val) in root.iter_mut() {
        let Some(events_map) = top_val.as_object_mut() else {
            continue;
        };
        for (ev_name, ev_val) in events_map.iter_mut() {
            let Some(arr) = ev_val.as_array_mut() else {
                continue;
            };
            let in_target = top_key == owner && ev_name == event;
            let desired = in_target.then_some((matcher, &desired_cmd));
            retain_cleaned_groups(arr, marker, desired, &mut placed, true);
        }
    }

    if !placed {
        let owner_map = ensure_object_field(&mut root, owner, file)?;
        let arr = ensure_array_field(owner_map, event, file)?;
        let entry = match matcher {
            Some(_) => build_wrapper_group(matcher, desired_cmd),
            None => desired_cmd,
        };
        arr.push(entry);
    }

    write_if_changed(file, existed, &before, &root)
}

/// Counts hook commands (any event, any owner, either shape) whose `command`
/// contains `marker`. Returns `0` when `file` does not exist.
pub fn count_marker(file: &Path, marker: &str) -> Result<usize> {
    let (root, existed) = read_json_object(file)?;
    if !existed {
        return Ok(0);
    }

    let mut count = 0;
    for top_val in root.values() {
        let Some(events_map) = top_val.as_object() else {
            continue;
        };
        for ev_val in events_map.values() {
            let Some(arr) = ev_val.as_array() else {
                continue;
            };
            for item in arr {
                if has_marker(item, marker) {
                    count += 1;
                }
                if let Some(hooks) = item.get("hooks").and_then(Value::as_array) {
                    count += hooks.iter().filter(|h| has_marker(h, marker)).count();
                }
            }
        }
    }
    Ok(count)
}

fn read_json_object(file: &Path) -> Result<(Map<String, Value>, bool)> {
    let text = match std::fs::read_to_string(file) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok((Map::new(), false)),
        Err(e) => return Err(AccountsError::io(file, e)),
    };
    let val: Value = serde_json::from_str(&text).map_err(|e| AccountsError::InvalidJson {
        path: file.to_path_buf(),
        reason: e.to_string(),
    })?;
    match val {
        Value::Object(map) => Ok((map, true)),
        _ => Err(AccountsError::InvalidJson {
            path: file.to_path_buf(),
            reason: "expected JSON object at root".to_string(),
        }),
    }
}

fn write_if_changed(
    file: &Path,
    existed: bool,
    before: &Map<String, Value>,
    after: &Map<String, Value>,
) -> Result<bool> {
    if existed && before == after {
        return Ok(false);
    }
    let mut out = serde_json::to_string_pretty(&Value::Object(after.clone())).map_err(|e| {
        AccountsError::InvalidJson {
            path: file.to_path_buf(),
            reason: e.to_string(),
        }
    })?;
    out.push('\n');
    so_core::fsutil::write_file_atomic(file, out.as_bytes())
        .map_err(|e| AccountsError::io(file, e))?;
    Ok(true)
}

fn ensure_object_field<'a>(
    map: &'a mut Map<String, Value>,
    key: &str,
    file: &Path,
) -> Result<&'a mut Map<String, Value>> {
    let val = map
        .entry(key.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    val.as_object_mut()
        .ok_or_else(|| AccountsError::InvalidJson {
            path: file.to_path_buf(),
            reason: format!("expected `{key}` to be a JSON object"),
        })
}

fn ensure_array_field<'a>(
    map: &'a mut Map<String, Value>,
    key: &str,
    file: &Path,
) -> Result<&'a mut Vec<Value>> {
    let val = map
        .entry(key.to_string())
        .or_insert_with(|| Value::Array(Vec::new()));
    val.as_array_mut()
        .ok_or_else(|| AccountsError::InvalidJson {
            path: file.to_path_buf(),
            reason: format!("expected `{key}` to be a JSON array"),
        })
}

fn build_command_entry(command: &str, timeout: u64, extra: &[(&str, Value)]) -> Value {
    let mut map = Map::new();
    map.insert("type".to_string(), Value::String("command".to_string()));
    map.insert("command".to_string(), Value::String(command.to_string()));
    map.insert("timeout".to_string(), Value::from(timeout));
    for (k, v) in extra {
        map.insert((*k).to_string(), v.clone());
    }
    Value::Object(map)
}

fn build_wrapper_group(matcher: Option<&str>, entry: Value) -> Value {
    let mut group = Map::new();
    if let Some(m) = matcher {
        group.insert("matcher".to_string(), Value::String(m.to_string()));
    }
    group.insert("hooks".to_string(), Value::Array(vec![entry]));
    Value::Object(group)
}

fn has_marker(entry: &Value, marker: &str) -> bool {
    entry
        .get("command")
        .and_then(Value::as_str)
        .is_some_and(|cmd| cmd.contains(marker))
}

/// Removes all command entries matching `marker` from `arr`, except that the
/// first matching entry in the target event with a matching shape/matcher is
/// replaced in-place with `desired_cmd`. Wrapper groups left with an empty
/// `hooks` array are dropped.
fn retain_cleaned_groups(
    arr: &mut Vec<Value>,
    marker: &str,
    desired: Option<(Option<&str>, &Value)>,
    placed: &mut bool,
    allow_direct: bool,
) {
    let mut kept = Vec::with_capacity(arr.len());
    for mut item in arr.drain(..) {
        if let Some(hooks) = item.get("hooks").and_then(Value::as_array) {
            let group_matcher = item.get("matcher").and_then(Value::as_str);
            let can_place_in_group = match desired {
                Some((want_matcher, _)) if !*placed => {
                    (!allow_direct || want_matcher.is_some()) && group_matcher == want_matcher
                }
                _ => false,
            };

            let mut new_hooks = Vec::with_capacity(hooks.len());
            if let Some(hooks_mut) = item.get_mut("hooks").and_then(Value::as_array_mut) {
                for h in hooks_mut.drain(..) {
                    if has_marker(&h, marker) {
                        if can_place_in_group
                            && !*placed
                            && let Some((_, desired_cmd)) = desired
                        {
                            new_hooks.push(desired_cmd.clone());
                            *placed = true;
                        }
                    } else {
                        new_hooks.push(h);
                    }
                }
                *hooks_mut = new_hooks;
            }
            if item
                .get("hooks")
                .and_then(Value::as_array)
                .is_some_and(|h| !h.is_empty())
            {
                kept.push(item);
            }
        } else if has_marker(&item, marker) {
            if allow_direct
                && !*placed
                && let Some((None, desired_cmd)) = desired
            {
                kept.push(desired_cmd.clone());
                *placed = true;
            }
        } else {
            kept.push(item);
        }
    }
    *arr = kept;
}

/// Status of one context tool (tokimi or OtherSkill) for an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolState {
    Ok,
    Unmanaged,
    NotFound(String),
    Missing(String),
    Duplicate(String),
}

impl fmt::Display for ToolState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ok => f.write_str("ok"),
            Self::Unmanaged => f.write_str("unmanaged"),
            Self::NotFound(detail) => write!(f, "not found ({detail})"),
            Self::Missing(detail) => write!(f, "missing ({detail})"),
            Self::Duplicate(detail) => write!(f, "duplicate ({detail})"),
        }
    }
}

/// Combined status of tokimi and OtherSkill for an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolStatus {
    pub tokimi: ToolState,
    pub otherskill: ToolState,
}

impl ToolStatus {
    /// True when both tools are [`ToolState::Ok`].
    pub fn is_ready(&self) -> bool {
        self.tokimi == ToolState::Ok && self.otherskill == ToolState::Ok
    }
}

impl fmt::Display for ToolStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "tokimi: {}, otherskill: {}",
            self.tokimi, self.otherskill
        )
    }
}

/// External command runner, abstracted for testing.
pub trait Exec {
    fn run(
        &self,
        program: &Path,
        args: &[String],
        env: &[(String, String)],
        cwd: &Path,
    ) -> Result<()>;
}

/// Runs external commands via `std::process::Command` with a 60-second timeout.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemExec;

const EXEC_TIMEOUT: Duration = Duration::from_secs(60);
const TOKIMI_BEGIN: &str = "<!-- tokimi-begin -->";
const TOKIMI_END: &str = "<!-- tokimi-end -->";

const CLAUDE_TOKIMI_HOOKS: &[(&str, Option<&str>, &str, &str, u64)] = &[
    (
        "SessionStart",
        None,
        "tokimi-activate.js",
        "/tokimi-activate.js",
        5,
    ),
    (
        "UserPromptSubmit",
        None,
        "tokimi-mode-tracker.js",
        "/tokimi-mode-tracker.js",
        5,
    ),
    (
        "PreToolUse",
        Some("Bash"),
        "tokimi-run.js",
        "/tokimi-run.js",
        5,
    ),
    (
        "PostToolUse",
        Some("Bash|Agent|WebFetch|WebSearch|Grep|Glob|mcp__.*"),
        "tokimi-compress-output.js",
        "/tokimi-compress-output.js",
        30,
    ),
];

impl Exec for SystemExec {
    fn run(
        &self,
        program: &Path,
        args: &[String],
        env: &[(String, String)],
        cwd: &Path,
    ) -> Result<()> {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in env {
            cmd.env(k, v);
        }

        let mut child = cmd.spawn().map_err(|e| AccountsError::io(program, e))?;
        let mut stdout_pipe = child.stdout.take();
        let mut stderr_pipe = child.stderr.take();

        std::thread::scope(|s| {
            let out_handle = s.spawn(move || {
                if let Some(ref mut out) = stdout_pipe {
                    let mut sink = Vec::new();
                    let _ = out.read_to_end(&mut sink);
                }
            });
            let err_handle = s.spawn(move || {
                let mut buf = Vec::new();
                if let Some(ref mut err) = stderr_pipe {
                    let _ = err.read_to_end(&mut buf);
                }
                buf
            });

            let deadline = Instant::now() + EXEC_TIMEOUT;
            let status = loop {
                match child.try_wait() {
                    Ok(Some(st)) => break Ok(st),
                    Ok(None) => {
                        if Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            break Err(AccountsError::CommandFailed {
                                program: program.display().to_string(),
                                reason: format!("timed out after {}s", EXEC_TIMEOUT.as_secs()),
                            });
                        }
                        std::thread::sleep(Duration::from_millis(15));
                    }
                    Err(e) => break Err(AccountsError::io(program, e)),
                }
            };

            let _ = out_handle.join();
            let stderr_bytes = err_handle.join().unwrap_or_default();

            let status = status?;
            if !status.success() {
                let tail = stderr_tail(&stderr_bytes);
                let reason = if tail.is_empty() {
                    format!("exited with {status}")
                } else {
                    format!("exited with {status}: {tail}")
                };
                return Err(AccountsError::CommandFailed {
                    program: program.display().to_string(),
                    reason,
                });
            }
            Ok(())
        })
    }
}

fn stderr_tail(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim();
    const MAX_CHARS: usize = 400;
    let total = trimmed.chars().count();
    if total <= MAX_CHARS {
        trimmed.to_string()
    } else {
        let skip = total - MAX_CHARS;
        trimmed.chars().skip(skip).collect()
    }
}

/// Checks whether tokimi and OtherSkill are configured for `account` without
/// writing files or running external commands.
pub fn check_account(account: &AccountFile, host: &HostEnv, cfg: &ContextTools) -> ToolStatus {
    let home = match host.expand(&account.home) {
        Ok(h) => h,
        Err(e) => {
            return ToolStatus {
                tokimi: ToolState::Missing(e.to_string()),
                otherskill: ToolState::Missing(e.to_string()),
            };
        }
    };

    if is_owner_default_home(account.harness, &home, host) {
        return ToolStatus {
            tokimi: ToolState::Unmanaged,
            otherskill: ToolState::Unmanaged,
        };
    }

    let tokimi = match resolve_tokimi(host, cfg) {
        Ok(_) => check_tokimi_for_harness(account.harness, &home),
        Err(msg) => ToolState::NotFound(msg),
    };

    let otherskill = match resolve_otherskill(host, cfg) {
        Ok(_) => check_otherskill_for_harness(account.harness, &home),
        Err(msg) => ToolState::NotFound(msg),
    };

    ToolStatus { tokimi, otherskill }
}

/// Prepares tokimi and OtherSkill in `account`'s home, then returns [`check_account`].
pub fn prepare_account(
    account: &AccountFile,
    host: &HostEnv,
    cfg: &ContextTools,
    exec: &dyn Exec,
) -> Result<ToolStatus> {
    let home = host.expand(&account.home)?;
    if is_owner_default_home(account.harness, &home, host) {
        return Ok(ToolStatus {
            tokimi: ToolState::Unmanaged,
            otherskill: ToolState::Unmanaged,
        });
    }

    if let Ok((tokimi_dir, node)) = resolve_tokimi(host, cfg) {
        prepare_tokimi_for_harness(account.harness, &home, &tokimi_dir, &node, exec)
            .map_err(|e| wrap_tool_err(account, "tokimi", e))?;
    }

    if let Ok(launcher) = resolve_otherskill(host, cfg) {
        prepare_otherskill_for_harness(account.harness, &home, host, &launcher, exec)
            .map_err(|e| wrap_tool_err(account, "otherskill", e))?;
    }

    Ok(check_account(account, host, cfg))
}

fn wrap_tool_err(account: &AccountFile, tool: &str, err: AccountsError) -> AccountsError {
    AccountsError::ContextTool {
        account: account.name.clone(),
        tool: tool.to_string(),
        reason: err.to_string(),
    }
}

fn is_owner_default_home(harness: Harness, home: &Path, host: &HostEnv) -> bool {
    let default = match harness {
        Harness::Claude => claude_default_home(host),
        Harness::Codex => host.home.join(".codex"),
        Harness::Opencode => opencode_default_home(host),
        Harness::Agy => host.home.clone(),
    };
    same_path(home, &default)
}

fn resolve_tokimi(
    host: &HostEnv,
    cfg: &ContextTools,
) -> std::result::Result<(PathBuf, PathBuf), String> {
    let raw = cfg
        .tokimi_dir
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "tokimi_dir is not set".to_string())?;
    let dir = host.expand(raw).map_err(|e| e.to_string())?;
    if !dir.join("bin/install.js").is_file() {
        return Err(format!("{} has no bin/install.js", dir.display()));
    }
    if !dir.join("hooks/tokimi-run.js").is_file() {
        return Err(format!("{} has no hooks/tokimi-run.js", dir.display()));
    }
    let node = resolve_binary("node", host.path_var.as_deref())
        .map_err(|_| "node not on PATH".to_string())?;
    Ok((dir, node))
}

fn resolve_otherskill(host: &HostEnv, cfg: &ContextTools) -> std::result::Result<PathBuf, String> {
    resolve_binary(&cfg.otherskill, host.path_var.as_deref())
        .map_err(|_| format!("{} not on PATH", cfg.otherskill))
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn agent_name(harness: Harness) -> &'static str {
    match harness {
        Harness::Claude => "claude",
        Harness::Codex => "codex",
        Harness::Agy => "antigravity",
        Harness::Opencode => "opencode",
    }
}

fn otherskill_marker(harness: Harness) -> String {
    format!("'find' '--agent' '{}'", agent_name(harness))
}

fn owner_otherskill_config(host: &HostEnv) -> Option<PathBuf> {
    let path = host.home.join(".config/otherskill/otherskill.config.json");
    path.is_file().then_some(path)
}

fn otherskill_command(launcher: &Path, host: &HostEnv, harness: Harness) -> String {
    let mut cmd = format!(
        "{} 'find' '--agent' {} '--home' {}",
        shell_quote(&launcher.to_string_lossy()),
        shell_quote(agent_name(harness)),
        shell_quote(&host.home.to_string_lossy()),
    );
    if let Some(cfg_path) = owner_otherskill_config(host) {
        cmd.push_str(" '--config' ");
        cmd.push_str(&shell_quote(&cfg_path.to_string_lossy()));
    }
    cmd
}

fn rewrite_opencode_plugin(raw: &str, stage_dir: &str, host: &HostEnv) -> Result<String> {
    let host_home_str = host.home.to_string_lossy();
    let rewritten = raw.replace(stage_dir, host_home_str.as_ref());
    let Some(cfg_path) = owner_otherskill_config(host) else {
        return Ok(rewritten);
    };
    let home_json =
        serde_json::to_string(host_home_str.as_ref()).map_err(|e| AccountsError::InvalidJson {
            path: host.home.clone(),
            reason: e.to_string(),
        })?;
    let cfg_json = serde_json::to_string(cfg_path.to_string_lossy().as_ref()).map_err(|e| {
        AccountsError::InvalidJson {
            path: cfg_path.clone(),
            reason: e.to_string(),
        }
    })?;
    let needle = format!("\"--home\",{home_json}");
    let replacement = format!("{needle},\"--config\",{cfg_json}");
    Ok(rewritten.replace(&needle, &replacement))
}

fn tokimi_hook_command(node: &Path, tokimi_dir: &Path, script: &str) -> String {
    let script_path = tokimi_dir.join("hooks").join(script);
    format!(
        "{} {}",
        shell_quote(&node.to_string_lossy()),
        shell_quote(&script_path.to_string_lossy()),
    )
}

fn check_tokimi_for_harness(harness: Harness, home: &Path) -> ToolState {
    match harness {
        Harness::Claude => {
            let file = home.join("settings.json");
            let markers: Vec<&str> = CLAUDE_TOKIMI_HOOKS.iter().map(|h| h.3).collect();
            check_json_markers(&file, &markers)
        }
        Harness::Codex => check_agents_md_begin(&home.join("AGENTS.md")),
        Harness::Opencode => {
            let oc = home.join("config/opencode");
            let st = check_agents_md_begin(&oc.join("AGENTS.md"));
            if st != ToolState::Ok {
                return st;
            }
            let idx = oc.join("plugins/tokimi/index.js");
            if idx.is_file() {
                ToolState::Ok
            } else {
                ToolState::Missing(format!("{} missing", idx.display()))
            }
        }
        Harness::Agy => {
            let file = home.join(".gemini/config/hooks.json");
            check_json_markers(&file, &["/tokimi-run.js"])
        }
    }
}

fn check_otherskill_for_harness(harness: Harness, home: &Path) -> ToolState {
    match harness {
        Harness::Claude => {
            let marker = otherskill_marker(harness);
            check_json_markers(&home.join("settings.json"), &[&marker])
        }
        Harness::Codex => {
            let marker = otherskill_marker(harness);
            check_json_markers(&home.join("hooks.json"), &[&marker])
        }
        Harness::Opencode => {
            let plugin = home.join("config/opencode/plugins/otherskill.ts");
            match std::fs::read_to_string(&plugin) {
                Ok(text) if text.contains("\"--agent\",\"opencode\"") => ToolState::Ok,
                Ok(_) => ToolState::Missing(format!(
                    "{} missing \"--agent\",\"opencode\"",
                    plugin.display()
                )),
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    ToolState::Missing(format!("{} missing", plugin.display()))
                }
                Err(e) => ToolState::Missing(e.to_string()),
            }
        }
        Harness::Agy => {
            let marker = otherskill_marker(harness);
            check_json_markers(&home.join(".gemini/config/hooks.json"), &[&marker])
        }
    }
}

fn check_json_markers(file: &Path, markers: &[&str]) -> ToolState {
    let mut missing = None;
    for &marker in markers {
        match count_marker(file, marker) {
            Ok(0) => {
                if missing.is_none() {
                    missing = Some(format!("{marker} missing in {}", file.display()));
                }
            }
            Ok(1) => {}
            Ok(n) => {
                return ToolState::Duplicate(format!(
                    "{marker} appears {n} times in {}",
                    file.display()
                ));
            }
            Err(e) => return ToolState::Missing(e.to_string()),
        }
    }
    match missing {
        Some(msg) => ToolState::Missing(msg),
        None => ToolState::Ok,
    }
}

fn check_agents_md_begin(file: &Path) -> ToolState {
    let text = match std::fs::read_to_string(file) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return ToolState::Missing(format!("{} missing", file.display()));
        }
        Err(e) => return ToolState::Missing(e.to_string()),
    };
    match text.matches(TOKIMI_BEGIN).count() {
        0 => ToolState::Missing(format!("{TOKIMI_BEGIN} missing in {}", file.display())),
        1 => ToolState::Ok,
        n => ToolState::Duplicate(format!(
            "{TOKIMI_BEGIN} appears {n} times in {}",
            file.display()
        )),
    }
}

fn prepare_tokimi_for_harness(
    harness: Harness,
    home: &Path,
    tokimi_dir: &Path,
    node: &Path,
    exec: &dyn Exec,
) -> Result<()> {
    let install_js = tokimi_dir
        .join("bin/install.js")
        .to_string_lossy()
        .into_owned();
    match harness {
        Harness::Claude => {
            let file = home.join("settings.json");
            for &(event, matcher, script, marker, timeout) in CLAUDE_TOKIMI_HOOKS {
                let cmd = tokimi_hook_command(node, tokimi_dir, script);
                ensure_command_hook(&file, event, matcher, &cmd, marker, timeout, &[])?;
            }
            Ok(())
        }
        Harness::Codex => {
            let stage = tempfile::tempdir().map_err(|e| AccountsError::io(home, e))?;
            let stage_path = stage.path();
            let stage_s = stage_path.to_string_lossy().into_owned();
            let stage_xdg = stage_path.join(".config").to_string_lossy().into_owned();
            let stage_codex = stage_path.join(".codex").to_string_lossy().into_owned();
            exec.run(
                node,
                &[install_js.clone(), "--only".into(), "codex".into()],
                &[
                    ("TOKIMI_HOME".into(), stage_s),
                    ("XDG_CONFIG_HOME".into(), stage_xdg),
                    ("CODEX_HOME".into(), stage_codex),
                ],
                stage_path,
            )?;

            let staged_agents = stage_path.join(".codex/AGENTS.md");
            let staged_text = std::fs::read_to_string(&staged_agents)
                .map_err(|e| AccountsError::io(&staged_agents, e))?;
            let block = extract_tokimi_block(&staged_text, &staged_agents)?;
            upsert_tokimi_block(&home.join("AGENTS.md"), block)?;

            so_core::fsutil::create_private_dirs(home).map_err(|e| AccountsError::io(home, e))?;
            let h_str = home.to_string_lossy().into_owned();
            let h_xdg = home.join(".config").to_string_lossy().into_owned();
            exec.run(
                node,
                &[
                    install_js,
                    "mcp".into(),
                    "wrap".into(),
                    "--only".into(),
                    "codex".into(),
                ],
                &[
                    ("TOKIMI_HOME".into(), h_str.clone()),
                    ("CODEX_HOME".into(), h_str),
                    ("XDG_CONFIG_HOME".into(), h_xdg),
                ],
                home,
            )
        }
        Harness::Opencode => {
            let stage = tempfile::tempdir().map_err(|e| AccountsError::io(home, e))?;
            let stage_path = stage.path();
            let stage_s = stage_path.to_string_lossy().into_owned();
            let stage_xdg = stage_path.join(".config").to_string_lossy().into_owned();
            exec.run(
                node,
                &[install_js, "--only".into(), "opencode".into()],
                &[
                    ("TOKIMI_HOME".into(), stage_s),
                    ("XDG_CONFIG_HOME".into(), stage_xdg),
                ],
                stage_path,
            )?;

            let staged_oc = stage_path.join(".config/opencode");
            let staged_agents = staged_oc.join("AGENTS.md");
            let staged_text = std::fs::read_to_string(&staged_agents)
                .map_err(|e| AccountsError::io(&staged_agents, e))?;
            let block = extract_tokimi_block(&staged_text, &staged_agents)?;

            let dest_oc = home.join("config/opencode");
            upsert_tokimi_block(&dest_oc.join("AGENTS.md"), block)?;
            copy_dir_overwrite(
                &staged_oc.join("plugins/tokimi"),
                &dest_oc.join("plugins/tokimi"),
            )
        }
        Harness::Agy => {
            let hooks_file = home.join(".gemini/config/hooks.json");
            let cmd = tokimi_hook_command(node, tokimi_dir, "tokimi-run.js");
            ensure_agy_hook(
                &hooks_file,
                "tokimi",
                "PreToolUse",
                Some("run_command"),
                &cmd,
                "/tokimi-run.js",
                10,
            )?;
            let h_str = home.to_string_lossy().into_owned();
            let h_xdg = home.join(".config").to_string_lossy().into_owned();
            exec.run(
                node,
                &[
                    install_js,
                    "mcp".into(),
                    "wrap".into(),
                    "--only".into(),
                    "antigravity".into(),
                ],
                &[
                    ("TOKIMI_HOME".into(), h_str),
                    ("XDG_CONFIG_HOME".into(), h_xdg),
                ],
                home,
            )
        }
    }
}

fn prepare_otherskill_for_harness(
    harness: Harness,
    home: &Path,
    host: &HostEnv,
    launcher: &Path,
    exec: &dyn Exec,
) -> Result<()> {
    let marker = otherskill_marker(harness);
    let cmd = otherskill_command(launcher, host, harness);
    match harness {
        Harness::Claude => {
            ensure_command_hook(
                &home.join("settings.json"),
                "UserPromptSubmit",
                None,
                &cmd,
                &marker,
                66,
                &[],
            )?;
            Ok(())
        }
        Harness::Codex => {
            ensure_command_hook(
                &home.join("hooks.json"),
                "UserPromptSubmit",
                None,
                &cmd,
                &marker,
                66,
                &[("additionalContextLimit", Value::from(100_000))],
            )?;
            Ok(())
        }
        Harness::Opencode => {
            let stage2 = tempfile::tempdir().map_err(|e| AccountsError::io(home, e))?;
            let stage2_path = stage2.path();
            let stage2_str = stage2_path.to_string_lossy().into_owned();
            exec.run(
                launcher,
                &[
                    "setup".into(),
                    "--agent".into(),
                    "opencode".into(),
                    "--home".into(),
                    stage2_str.clone(),
                    "--scope".into(),
                    "global".into(),
                    "--non-interactive".into(),
                    "--no-companion".into(),
                ],
                &[],
                stage2_path,
            )?;

            let src_plugin = stage2_path.join(".config/opencode/plugins/otherskill.ts");
            let raw = std::fs::read_to_string(&src_plugin)
                .map_err(|e| AccountsError::io(&src_plugin, e))?;
            let rewritten = rewrite_opencode_plugin(&raw, &stage2_str, host)?;

            let dst_plugin = home.join("config/opencode/plugins/otherskill.ts");
            let existing = read_optional_string(&dst_plugin)?;
            write_text_if_changed(&dst_plugin, existing.as_deref(), &rewritten)
        }
        Harness::Agy => {
            ensure_agy_hook(
                &home.join(".gemini/config/hooks.json"),
                "otherskill",
                "PreInvocation",
                None,
                &cmd,
                &marker,
                66,
            )?;
            Ok(())
        }
    }
}

fn extract_tokimi_block<'a>(text: &'a str, src: &Path) -> Result<&'a str> {
    let start = text
        .find(TOKIMI_BEGIN)
        .ok_or_else(|| AccountsError::CommandFailed {
            program: src.display().to_string(),
            reason: format!("missing {TOKIMI_BEGIN}"),
        })?;
    let end_rel = text[start..]
        .find(TOKIMI_END)
        .ok_or_else(|| AccountsError::CommandFailed {
            program: src.display().to_string(),
            reason: format!("missing {TOKIMI_END}"),
        })?;
    Ok(&text[start..start + end_rel + TOKIMI_END.len()])
}

fn read_optional_string(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(AccountsError::io(path, e)),
    }
}

fn write_text_if_changed(path: &Path, existing: Option<&str>, next: &str) -> Result<()> {
    if existing == Some(next) {
        return Ok(());
    }
    so_core::fsutil::write_file_atomic(path, next.as_bytes())
        .map_err(|e| AccountsError::io(path, e))
}

fn upsert_tokimi_block(target: &Path, block: &str) -> Result<()> {
    let existing = read_optional_string(target)?;
    let next = match existing.as_deref() {
        Some(cur) => {
            if let Some(start) = cur.find(TOKIMI_BEGIN)
                && let Some(end_rel) = cur[start..].find(TOKIMI_END)
            {
                let end = start + end_rel + TOKIMI_END.len();
                format!("{}{}{}", &cur[..start], block, &cur[end..])
            } else if cur.is_empty() {
                format!("{block}\n")
            } else if cur.ends_with("\n\n") {
                format!("{cur}{block}\n")
            } else if cur.ends_with('\n') {
                format!("{cur}\n{block}\n")
            } else {
                format!("{cur}\n\n{block}\n")
            }
        }
        None => format!("{block}\n"),
    };
    write_text_if_changed(target, existing.as_deref(), &next)
}

fn copy_dir_overwrite(src: &Path, dst: &Path) -> Result<()> {
    so_core::fsutil::create_private_dirs(dst).map_err(|e| AccountsError::io(dst, e))?;
    let entries = std::fs::read_dir(src).map_err(|e| AccountsError::io(src, e))?;
    for entry in entries {
        let entry = entry.map_err(|e| AccountsError::io(src, e))?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let ft = entry
            .file_type()
            .map_err(|e| AccountsError::io(&src_path, e))?;
        if ft.is_dir() {
            copy_dir_overwrite(&src_path, &dst_path)?;
        } else {
            let bytes = std::fs::read(&src_path).map_err(|e| AccountsError::io(&src_path, e))?;
            let unchanged = std::fs::read(&dst_path).is_ok_and(|cur| cur == bytes);
            if !unchanged {
                so_core::fsutil::write_file_atomic(&dst_path, &bytes)
                    .map_err(|e| AccountsError::io(&dst_path, e))?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn command_hook_creates_from_nothing_with_and_without_matcher() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("nested/dir/settings.json");

        let changed = ensure_command_hook(
            &file,
            "UserPromptSubmit",
            None,
            "'/usr/bin/otherskill' 'find' '--agent' 'codex'",
            "otherskill",
            66,
            &[("additionalContextLimit", json!(100_000))],
        )
        .unwrap();
        assert!(changed);
        let raw = std::fs::read_to_string(&file).unwrap();
        assert!(raw.ends_with('\n'));
        let val: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            val,
            json!({
                "hooks": {
                    "UserPromptSubmit": [
                        {
                            "hooks": [
                                {
                                    "type": "command",
                                    "command": "'/usr/bin/otherskill' 'find' '--agent' 'codex'",
                                    "timeout": 66,
                                    "additionalContextLimit": 100_000
                                }
                            ]
                        }
                    ]
                }
            })
        );

        let changed2 = ensure_command_hook(
            &file,
            "PreToolUse",
            Some("Bash"),
            "'/usr/bin/node' '/opt/tokimi/hooks/tokimi-run.js'",
            "tokimi-run",
            5,
            &[],
        )
        .unwrap();
        assert!(changed2);
        let val2: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(
            val2["hooks"]["PreToolUse"],
            json!([
                {
                    "matcher": "Bash",
                    "hooks": [
                        {
                            "type": "command",
                            "command": "'/usr/bin/node' '/opt/tokimi/hooks/tokimi-run.js'",
                            "timeout": 5
                        }
                    ]
                }
            ])
        );
        assert_eq!(count_marker(&file, "otherskill").unwrap(), 1);
        assert_eq!(count_marker(&file, "tokimi-run").unwrap(), 1);
    }

    #[test]
    fn agy_hook_creates_from_nothing_both_shapes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".gemini/config/hooks.json");

        let changed = ensure_agy_hook(
            &file,
            "otherskill",
            "PreInvocation",
            None,
            "'/usr/bin/otherskill' 'find' '--agent' 'antigravity'",
            "otherskill",
            66,
        )
        .unwrap();
        assert!(changed);

        let changed2 = ensure_agy_hook(
            &file,
            "tokimi",
            "PreToolUse",
            Some("run_command"),
            "'/usr/bin/node' '/opt/tokimi/hooks/tokimi-run.js'",
            "tokimi-run",
            10,
        )
        .unwrap();
        assert!(changed2);

        let raw = std::fs::read_to_string(&file).unwrap();
        assert!(raw.ends_with('\n'));
        let val: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            val,
            json!({
                "otherskill": {
                    "PreInvocation": [
                        {
                            "type": "command",
                            "command": "'/usr/bin/otherskill' 'find' '--agent' 'antigravity'",
                            "timeout": 66
                        }
                    ]
                },
                "tokimi": {
                    "PreToolUse": [
                        {
                            "matcher": "run_command",
                            "hooks": [
                                {
                                    "type": "command",
                                    "command": "'/usr/bin/node' '/opt/tokimi/hooks/tokimi-run.js'",
                                    "timeout": 10
                                }
                            ]
                        }
                    ]
                }
            })
        );
    }

    #[test]
    fn merges_preserving_unrelated_keys_and_entry_order() {
        let dir = tempfile::tempdir().unwrap();
        let claude_file = dir.path().join("settings.json");
        std::fs::write(
            &claude_file,
            serde_json::to_string_pretty(&json!({
                "theme": "dark",
                "hooks": {
                    "PreToolUse": [
                        {
                            "matcher": "Write",
                            "hooks": [{"type": "command", "command": "first-unrelated", "timeout": 1}]
                        },
                        {
                            "matcher": "Read",
                            "hooks": [{"type": "command", "command": "second-unrelated", "timeout": 2}]
                        }
                    ],
                    "Stop": [
                        {
                            "hooks": [{"type": "command", "command": "on-stop", "timeout": 3}]
                        }
                    ]
                }
            }))
            .unwrap(),
        )
        .unwrap();

        assert!(
            ensure_command_hook(
                &claude_file,
                "PreToolUse",
                Some("Bash"),
                "node /tokimi/tokimi-run.js",
                "tokimi-run",
                5,
                &[],
            )
            .unwrap()
        );

        let val: Value =
            serde_json::from_str(&std::fs::read_to_string(&claude_file).unwrap()).unwrap();
        assert_eq!(val["theme"], "dark");
        assert_eq!(val["hooks"]["Stop"][0]["hooks"][0]["command"], "on-stop");
        let pre = val["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 3);
        assert_eq!(pre[0]["hooks"][0]["command"], "first-unrelated");
        assert_eq!(pre[1]["hooks"][0]["command"], "second-unrelated");
        assert_eq!(pre[2]["hooks"][0]["command"], "node /tokimi/tokimi-run.js");

        let agy_file = dir.path().join("agy_hooks.json");
        std::fs::write(
            &agy_file,
            serde_json::to_string_pretty(&json!({
                "custom_owner": {
                    "PreInvocation": [
                        {"type": "command", "command": "alpha", "timeout": 1},
                        {"type": "command", "command": "beta", "timeout": 2}
                    ]
                }
            }))
            .unwrap(),
        )
        .unwrap();

        assert!(
            ensure_agy_hook(
                &agy_file,
                "custom_owner",
                "PreInvocation",
                None,
                "otherskill find",
                "otherskill",
                66,
            )
            .unwrap()
        );
        let aval: Value =
            serde_json::from_str(&std::fs::read_to_string(&agy_file).unwrap()).unwrap();
        let arr = aval["custom_owner"]["PreInvocation"].as_array().unwrap();
        assert_eq!(arr.len(), 3);
        assert_eq!(arr[0]["command"], "alpha");
        assert_eq!(arr[1]["command"], "beta");
        assert_eq!(arr[2]["command"], "otherskill find");
    }

    #[test]
    fn idempotent_second_call_returns_false_and_byte_identical() {
        let dir = tempfile::tempdir().unwrap();
        let claude_file = dir.path().join("settings.json");
        assert!(
            ensure_command_hook(
                &claude_file,
                "UserPromptSubmit",
                None,
                "otherskill find",
                "otherskill",
                66,
                &[],
            )
            .unwrap()
        );
        let first_bytes = std::fs::read(&claude_file).unwrap();
        assert!(
            !ensure_command_hook(
                &claude_file,
                "UserPromptSubmit",
                None,
                "otherskill find",
                "otherskill",
                66,
                &[],
            )
            .unwrap()
        );
        assert_eq!(std::fs::read(&claude_file).unwrap(), first_bytes);

        let agy_file = dir.path().join("hooks.json");
        assert!(
            ensure_agy_hook(
                &agy_file,
                "tokimi",
                "PreToolUse",
                Some("run_command"),
                "node /tokimi/tokimi-run.js",
                "tokimi-run",
                10,
            )
            .unwrap()
        );
        let agy_bytes = std::fs::read(&agy_file).unwrap();
        assert!(
            !ensure_agy_hook(
                &agy_file,
                "tokimi",
                "PreToolUse",
                Some("run_command"),
                "node /tokimi/tokimi-run.js",
                "tokimi-run",
                10,
            )
            .unwrap()
        );
        assert_eq!(std::fs::read(&agy_file).unwrap(), agy_bytes);
    }

    #[test]
    fn duplicate_collapse_across_events_and_drop_empty_wrappers() {
        let dir = tempfile::tempdir().unwrap();
        let claude_file = dir.path().join("settings.json");
        std::fs::write(
            &claude_file,
            serde_json::to_string_pretty(&json!({
                "hooks": {
                    "SessionStart": [
                        {
                            "matcher": "Old",
                            "hooks": [{"type": "command", "command": "old tokimi-run 1", "timeout": 5}]
                        },
                        {
                            "hooks": [{"type": "command", "command": "keep-me", "timeout": 5}]
                        }
                    ],
                    "PreToolUse": [
                        {
                            "matcher": "Bash",
                            "hooks": [
                                {"type": "command", "command": "old tokimi-run 2", "timeout": 5},
                                {"type": "command", "command": "unrelated-in-same-group", "timeout": 5}
                            ]
                        }
                    ]
                }
            }))
            .unwrap(),
        )
        .unwrap();

        assert_eq!(count_marker(&claude_file, "tokimi-run").unwrap(), 2);

        assert!(
            ensure_command_hook(
                &claude_file,
                "PreToolUse",
                Some("Bash"),
                "new tokimi-run",
                "tokimi-run",
                15,
                &[],
            )
            .unwrap()
        );

        assert_eq!(count_marker(&claude_file, "tokimi-run").unwrap(), 1);
        let val: Value =
            serde_json::from_str(&std::fs::read_to_string(&claude_file).unwrap()).unwrap();
        // Empty wrapper group "Old" was dropped, "keep-me" stayed.
        let session_start = val["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(session_start.len(), 1);
        assert_eq!(session_start[0]["hooks"][0]["command"], "keep-me");
        // In PreToolUse, the unrelated entry in the same group stayed and our entry was updated.
        let pre = val["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 1);
        let hooks = pre[0]["hooks"].as_array().unwrap();
        assert_eq!(hooks.len(), 2);
        assert_eq!(hooks[0]["command"], "new tokimi-run");
        assert_eq!(hooks[0]["timeout"], 15);
        assert_eq!(hooks[1]["command"], "unrelated-in-same-group");

        // Agy duplicate collapse across events
        let agy_file = dir.path().join("agy.json");
        std::fs::write(
            &agy_file,
            serde_json::to_string_pretty(&json!({
                "tokimi": {
                    "SessionStart": [
                        {"type": "command", "command": "dup tokimi-run 1", "timeout": 5}
                    ],
                    "PreToolUse": [
                        {"matcher": "run_command", "hooks": [{"type": "command", "command": "dup tokimi-run 2", "timeout": 5}]},
                        {"type": "command", "command": "unrelated", "timeout": 5}
                    ]
                }
            }))
            .unwrap(),
        )
        .unwrap();

        assert_eq!(count_marker(&agy_file, "tokimi-run").unwrap(), 2);
        assert!(
            ensure_agy_hook(
                &agy_file,
                "tokimi",
                "PreToolUse",
                Some("run_command"),
                "final tokimi-run",
                "tokimi-run",
                10,
            )
            .unwrap()
        );
        assert_eq!(count_marker(&agy_file, "tokimi-run").unwrap(), 1);
        let aval: Value =
            serde_json::from_str(&std::fs::read_to_string(&agy_file).unwrap()).unwrap();
        assert_eq!(aval["tokimi"]["SessionStart"].as_array().unwrap().len(), 0);
        let pre_agy = aval["tokimi"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre_agy.len(), 2);
        assert_eq!(pre_agy[0]["hooks"][0]["command"], "final tokimi-run");
        assert_eq!(pre_agy[1]["command"], "unrelated");
    }

    #[test]
    fn changed_command_replaces_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");

        assert!(
            ensure_command_hook(
                &file,
                "UserPromptSubmit",
                None,
                "v1 otherskill find",
                "otherskill",
                66,
                &[],
            )
            .unwrap()
        );
        assert!(
            ensure_command_hook(
                &file,
                "UserPromptSubmit",
                None,
                "v2 otherskill find",
                "otherskill",
                66,
                &[],
            )
            .unwrap()
        );
        assert_eq!(count_marker(&file, "otherskill").unwrap(), 1);
        let val: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(
            val["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"],
            "v2 otherskill find"
        );
    }

    #[test]
    fn malformed_json_errors_and_leaves_file_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("broken.json");
        let original = b"{not valid json";
        std::fs::write(&file, original).unwrap();

        assert!(ensure_command_hook(&file, "PreToolUse", None, "cmd", "cmd", 5, &[]).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), original);

        assert!(ensure_agy_hook(&file, "tokimi", "PreToolUse", None, "cmd", "cmd", 5).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), original);

        assert!(count_marker(&file, "cmd").is_err());
        assert_eq!(std::fs::read(&file).unwrap(), original);
    }

    #[test]
    fn count_marker_missing_and_both_shapes() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does_not_exist.json");
        assert_eq!(count_marker(&missing, "tokimi").unwrap(), 0);

        let mixed = dir.path().join("mixed.json");
        std::fs::write(
            &mixed,
            serde_json::to_string_pretty(&json!({
                "hooks": {
                    "PreToolUse": [
                        {"matcher": "Bash", "hooks": [{"type": "command", "command": "node tokimi-run.js", "timeout": 5}]}
                    ]
                },
                "tokimi": {
                    "PreToolUse": [
                        {"type": "command", "command": "node tokimi-run.js", "timeout": 10},
                        {"matcher": "run_command", "hooks": [{"type": "command", "command": "node tokimi-run.js", "timeout": 10}]}
                    ]
                }
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(count_marker(&mixed, "tokimi-run").unwrap(), 3);
        assert_eq!(count_marker(&mixed, "otherskill").unwrap(), 0);
    }

    use crate::testutil::{host as test_host, stub_bin};
    use so_core::Platform;
    use std::cell::RefCell;

    #[derive(Debug, Clone)]
    struct RecordedCall {
        program: PathBuf,
        args: Vec<String>,
        env: Vec<(String, String)>,
        cwd: PathBuf,
    }

    struct FakeExec {
        calls: RefCell<Vec<RecordedCall>>,
        fail_on: Option<String>,
    }

    impl FakeExec {
        fn new() -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                fail_on: None,
            }
        }

        fn failing(needle: &str) -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                fail_on: Some(needle.to_string()),
            }
        }

        fn env_val<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
            env.iter()
                .rev()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
        }
    }

    impl Exec for FakeExec {
        fn run(
            &self,
            program: &Path,
            args: &[String],
            env: &[(String, String)],
            cwd: &Path,
        ) -> Result<()> {
            self.calls.borrow_mut().push(RecordedCall {
                program: program.to_path_buf(),
                args: args.to_vec(),
                env: env.to_vec(),
                cwd: cwd.to_path_buf(),
            });

            if let Some(needle) = &self.fail_on
                && args.iter().any(|a| a.contains(needle))
            {
                return Err(AccountsError::CommandFailed {
                    program: program.display().to_string(),
                    reason: format!("simulated failure on {needle}"),
                });
            }

            if args.iter().any(|a| a == "--only") && args.iter().any(|a| a == "codex") {
                if args.iter().any(|a| a == "mcp") {
                    let codex_home = PathBuf::from(Self::env_val(env, "CODEX_HOME").unwrap());
                    std::fs::create_dir_all(&codex_home).unwrap();
                    std::fs::write(codex_home.join("mcp_wrapped"), b"1\n").unwrap();
                } else {
                    let codex_home = PathBuf::from(Self::env_val(env, "CODEX_HOME").unwrap());
                    std::fs::create_dir_all(&codex_home).unwrap();
                    std::fs::write(
                        codex_home.join("AGENTS.md"),
                        "# Header\n<!-- tokimi-begin -->\nUse tokimi\n<!-- tokimi-end -->\n",
                    )
                    .unwrap();
                }
            } else if args.iter().any(|a| a == "--only") && args.iter().any(|a| a == "opencode") {
                let xdg = PathBuf::from(Self::env_val(env, "XDG_CONFIG_HOME").unwrap());
                let oc = xdg.join("opencode");
                std::fs::create_dir_all(oc.join("plugins/tokimi")).unwrap();
                std::fs::write(
                    oc.join("AGENTS.md"),
                    "<!-- tokimi-begin -->\nUse tokimi opencode\n<!-- tokimi-end -->\n",
                )
                .unwrap();
                std::fs::write(oc.join("plugins/tokimi/index.js"), b"export default {};\n")
                    .unwrap();
                std::fs::write(oc.join("plugins/tokimi/helper.js"), b"// helper\n").unwrap();
            } else if args.iter().any(|a| a == "--only") && args.iter().any(|a| a == "antigravity")
            {
                let tokimi_home = PathBuf::from(Self::env_val(env, "TOKIMI_HOME").unwrap());
                let cfg_dir = tokimi_home.join(".gemini/config");
                std::fs::create_dir_all(&cfg_dir).unwrap();
                std::fs::write(cfg_dir.join("mcp_config.json"), b"{}\n").unwrap();
            } else if args.first().map(String::as_str) == Some("setup") {
                let home_idx = args.iter().position(|a| a == "--home").unwrap() + 1;
                let stage = PathBuf::from(&args[home_idx]);
                let plugin = stage.join(".config/opencode/plugins/otherskill.ts");
                std::fs::create_dir_all(plugin.parent().unwrap()).unwrap();
                std::fs::write(
                    &plugin,
                    format!(
                        "const args = [\"find\",\"--agent\",\"opencode\",\"--home\",\"{}\"];\n",
                        stage.display()
                    ),
                )
                .unwrap();
            }

            Ok(())
        }
    }

    fn setup_env() -> (tempfile::TempDir, HostEnv, ContextTools, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let host = test_host(dir.path(), Platform::Linux);
        let node = stub_bin(dir.path(), "node");
        let otherskill = stub_bin(dir.path(), "otherskill");
        let tokimi_dir = dir.path().join("tokimi");
        std::fs::create_dir_all(tokimi_dir.join("bin")).unwrap();
        std::fs::create_dir_all(tokimi_dir.join("hooks")).unwrap();
        std::fs::write(tokimi_dir.join("bin/install.js"), b"// install\n").unwrap();
        std::fs::write(tokimi_dir.join("hooks/tokimi-run.js"), b"// run\n").unwrap();

        let cfg = ContextTools {
            tokimi_dir: Some("~/tokimi".to_string()),
            otherskill: "otherskill".to_string(),
            ..ContextTools::default()
        };
        (dir, host, cfg, node, otherskill)
    }

    fn acct(name: &str, harness: Harness, home: &str) -> AccountFile {
        AccountFile::new(name, harness, home, harness.as_str()).unwrap()
    }

    #[test]
    fn claude_prepare_check_idempotent_and_duplicate() {
        let (dir, host, cfg, node, otherskill) = setup_env();
        let a = acct("claude-two", Harness::Claude, "~/.claude-two");
        let exec = FakeExec::new();

        let before = check_account(&a, &host, &cfg);
        assert!(!before.is_ready());
        assert!(matches!(before.tokimi, ToolState::Missing(_)));
        assert!(matches!(before.otherskill, ToolState::Missing(_)));

        let after = prepare_account(&a, &host, &cfg, &exec).unwrap();
        assert!(after.is_ready(), "unexpected status: {after}");
        assert_eq!(after.to_string(), "tokimi: ok, otherskill: ok");
        assert!(exec.calls.borrow().is_empty());

        let settings = dir.path().join(".claude-two/settings.json");
        let first_bytes = std::fs::read(&settings).unwrap();
        let text = String::from_utf8(first_bytes.clone()).unwrap();
        assert!(text.contains(&format!("'{}'", node.display())));
        assert!(text.contains(&format!(
            "'{}' 'find' '--agent' 'claude'",
            otherskill.display()
        )));

        let second = prepare_account(&a, &host, &cfg, &exec).unwrap();
        assert!(second.is_ready());
        assert_eq!(std::fs::read(&settings).unwrap(), first_bytes);

        // Duplicate entry -> Duplicate
        let mut v: Value = serde_json::from_slice(&first_bytes).unwrap();
        v["hooks"]["PreToolUse"]
            .as_array_mut()
            .unwrap()
            .push(json!({"matcher": "Bash", "hooks": [{"type": "command", "command": "/tokimi-run.js", "timeout": 5}]}));
        std::fs::write(&settings, serde_json::to_vec(&v).unwrap()).unwrap();
        let dup = check_account(&a, &host, &cfg);
        assert!(matches!(dup.tokimi, ToolState::Duplicate(_)));
        assert_eq!(dup.otherskill, ToolState::Ok);
    }

    #[test]
    fn codex_prepare_check_idempotent_stage_env_and_duplicate() {
        let (dir, host, cfg, node, _otherskill) = setup_env();
        let a = acct("codex-two", Harness::Codex, "~/.codex-two");
        let h = dir.path().join(".codex-two");
        std::fs::create_dir_all(&h).unwrap();
        std::fs::write(h.join("AGENTS.md"), "# Existing\n").unwrap();
        let exec = FakeExec::new();

        let before = check_account(&a, &host, &cfg);
        assert!(matches!(before.tokimi, ToolState::Missing(_)));
        assert!(matches!(before.otherskill, ToolState::Missing(_)));

        let after = prepare_account(&a, &host, &cfg, &exec).unwrap();
        assert!(after.is_ready(), "unexpected status: {after}");

        let agents_bytes = std::fs::read(h.join("AGENTS.md")).unwrap();
        let hooks_bytes = std::fs::read(h.join("hooks.json")).unwrap();
        let agents_str = String::from_utf8(agents_bytes.clone()).unwrap();
        assert!(agents_str.starts_with("# Existing\n\n<!-- tokimi-begin -->"));
        assert!(
            String::from_utf8(hooks_bytes.clone())
                .unwrap()
                .contains("100000")
        );

        // Verify env passed to FakeExec: stage for install, H for mcp wrap.
        let calls = exec.calls.borrow();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].program, node);
        assert!(calls[0].args.ends_with(&["--only".into(), "codex".into()]));
        let install_env = &calls[0].env;
        let tokimi_home_stage = FakeExec::env_val(install_env, "TOKIMI_HOME").unwrap();
        assert_ne!(tokimi_home_stage, h.to_string_lossy());
        assert_eq!(calls[0].cwd, Path::new(tokimi_home_stage));
        let wrap_env = &calls[1].env;
        assert_eq!(
            FakeExec::env_val(wrap_env, "CODEX_HOME").unwrap(),
            h.to_string_lossy()
        );
        assert_eq!(
            FakeExec::env_val(wrap_env, "TOKIMI_HOME").unwrap(),
            h.to_string_lossy()
        );
        drop(calls);

        // Second prepare leaves files byte-identical.
        prepare_account(&a, &host, &cfg, &exec).unwrap();
        assert_eq!(std::fs::read(h.join("AGENTS.md")).unwrap(), agents_bytes);
        assert_eq!(std::fs::read(h.join("hooks.json")).unwrap(), hooks_bytes);

        // Duplicate begin marker -> Duplicate
        std::fs::write(
            h.join("AGENTS.md"),
            "<!-- tokimi-begin -->\na\n<!-- tokimi-end -->\n<!-- tokimi-begin -->\nb\n<!-- tokimi-end -->\n",
        )
        .unwrap();
        let dup = check_account(&a, &host, &cfg);
        assert!(matches!(dup.tokimi, ToolState::Duplicate(_)));
    }

    #[test]
    fn opencode_prepare_check_idempotent_and_host_home_rewritten() {
        let (dir, host, cfg, _node, _otherskill) = setup_env();
        let a = acct("oc-two", Harness::Opencode, "~/.oc-two");
        let h = dir.path().join(".oc-two");
        let exec = FakeExec::new();

        let before = check_account(&a, &host, &cfg);
        assert!(matches!(before.tokimi, ToolState::Missing(_)));
        assert!(matches!(before.otherskill, ToolState::Missing(_)));

        let after = prepare_account(&a, &host, &cfg, &exec).unwrap();
        assert!(after.is_ready(), "unexpected status: {after}");

        let agents = h.join("config/opencode/AGENTS.md");
        let tokimi_idx = h.join("config/opencode/plugins/tokimi/index.js");
        let otherskill_ts = h.join("config/opencode/plugins/otherskill.ts");
        assert!(agents.is_file());
        assert!(tokimi_idx.is_file());
        let ts_bytes = std::fs::read(&otherskill_ts).unwrap();
        let ts_str = String::from_utf8(ts_bytes.clone()).unwrap();
        assert!(ts_str.contains("\"--agent\",\"opencode\""));
        assert!(ts_str.contains(&dir.path().display().to_string()));

        let agents_bytes = std::fs::read(&agents).unwrap();
        let idx_bytes = std::fs::read(&tokimi_idx).unwrap();
        prepare_account(&a, &host, &cfg, &exec).unwrap();
        assert_eq!(std::fs::read(&agents).unwrap(), agents_bytes);
        assert_eq!(std::fs::read(&tokimi_idx).unwrap(), idx_bytes);
        assert_eq!(std::fs::read(&otherskill_ts).unwrap(), ts_bytes);
    }

    #[test]
    fn agy_prepare_check_idempotent_and_duplicate() {
        let (dir, host, cfg, _node, _otherskill) = setup_env();
        let a = acct("agy-two", Harness::Agy, "~/.agy-two");
        let h = dir.path().join(".agy-two");
        let exec = FakeExec::new();

        let before = check_account(&a, &host, &cfg);
        assert!(matches!(before.tokimi, ToolState::Missing(_)));
        assert!(matches!(before.otherskill, ToolState::Missing(_)));

        let after = prepare_account(&a, &host, &cfg, &exec).unwrap();
        assert!(after.is_ready(), "unexpected status: {after}");

        let hooks = h.join(".gemini/config/hooks.json");
        let first_bytes = std::fs::read(&hooks).unwrap();
        assert!(h.join(".gemini/config/mcp_config.json").is_file());

        let calls = exec.calls.borrow();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].args.ends_with(&[
            "mcp".into(),
            "wrap".into(),
            "--only".into(),
            "antigravity".into()
        ]));
        let wrap_env = &calls[0].env;
        assert_eq!(
            FakeExec::env_val(wrap_env, "TOKIMI_HOME").unwrap(),
            h.to_string_lossy()
        );
        assert_eq!(
            FakeExec::env_val(wrap_env, "XDG_CONFIG_HOME").unwrap(),
            h.join(".config").to_string_lossy()
        );
        drop(calls);

        prepare_account(&a, &host, &cfg, &exec).unwrap();
        assert_eq!(std::fs::read(&hooks).unwrap(), first_bytes);

        // Duplicate otherskill entry -> Duplicate
        let mut v: Value = serde_json::from_slice(&first_bytes).unwrap();
        v["otherskill"]["PreInvocation"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type": "command", "command": "'otherskill' 'find' '--agent' 'antigravity'", "timeout": 66}));
        std::fs::write(&hooks, serde_json::to_vec(&v).unwrap()).unwrap();
        let dup = check_account(&a, &host, &cfg);
        assert_eq!(dup.tokimi, ToolState::Ok);
        assert!(matches!(dup.otherskill, ToolState::Duplicate(_)));
    }

    #[test]
    fn owner_default_homes_are_unmanaged_and_never_written() {
        let (dir, host, cfg, _node, _otherskill) = setup_env();
        let exec = FakeExec::new();
        let cases = [
            acct("claude-acc1", Harness::Claude, "~/.claude"),
            acct("codex-acc1", Harness::Codex, "~/.codex"),
            acct("oc-acc1", Harness::Opencode, "~/.local/share/opencode"),
            acct("agy-acc1", Harness::Agy, "~"),
        ];
        for a in cases {
            let st = prepare_account(&a, &host, &cfg, &exec).unwrap();
            assert_eq!(
                st,
                ToolStatus {
                    tokimi: ToolState::Unmanaged,
                    otherskill: ToolState::Unmanaged,
                },
                "failed for {}",
                a.name
            );
            assert_eq!(check_account(&a, &host, &cfg), st);
        }
        assert!(exec.calls.borrow().is_empty());
        assert!(!dir.path().join(".claude/settings.json").exists());
        assert!(!dir.path().join(".codex/hooks.json").exists());
        assert!(!dir.path().join(".gemini/config/hooks.json").exists());
    }

    #[test]
    fn tokimi_unset_reports_not_found_while_otherskill_still_prepared() {
        let (_dir, host, mut cfg, _node, _otherskill) = setup_env();
        cfg.tokimi_dir = None;
        let a = acct("claude-two", Harness::Claude, "~/.claude-two");
        let exec = FakeExec::new();

        let st = prepare_account(&a, &host, &cfg, &exec).unwrap();
        assert!(matches!(st.tokimi, ToolState::NotFound(_)));
        assert_eq!(st.otherskill, ToolState::Ok);
    }

    #[test]
    fn failed_exec_errors_naming_account_tool_and_cause() {
        let (_dir, host, cfg, _node, _otherskill) = setup_env();
        let a = acct("codex-two", Harness::Codex, "~/.codex-two");
        let exec = FakeExec::failing("codex");

        let err = prepare_account(&a, &host, &cfg, &exec)
            .unwrap_err()
            .to_string();
        assert!(err.contains("codex-two"), "missing account in: {err}");
        assert!(err.contains("tokimi"), "missing tool in: {err}");
        assert!(err.contains("simulated failure"), "missing cause in: {err}");
    }

    #[test]
    fn system_exec_runs_and_captures_stderr_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let exec = SystemExec;
        exec.run(
            Path::new("/bin/sh"),
            &["-c".into(), "true".into()],
            &[],
            dir.path(),
        )
        .unwrap();

        let err = exec
            .run(
                Path::new("/bin/sh"),
                &["-c".into(), "echo boom-stderr >&2; exit 3".into()],
                &[],
                dir.path(),
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("boom-stderr"), "missing stderr tail in: {err}");
    }

    #[test]
    fn claude_prepare_with_tokimi_run_in_dir_path_preserves_all_hooks() {
        let dir = tempfile::tempdir().unwrap();
        let host = test_host(dir.path(), Platform::Linux);
        let _node = stub_bin(dir.path(), "node");
        let _otherskill = stub_bin(dir.path(), "otherskill");
        let tokimi_dir = dir.path().join("opt/tokimi-run/tokimi");
        std::fs::create_dir_all(tokimi_dir.join("bin")).unwrap();
        std::fs::create_dir_all(tokimi_dir.join("hooks")).unwrap();
        std::fs::write(tokimi_dir.join("bin/install.js"), b"// install\n").unwrap();
        std::fs::write(tokimi_dir.join("hooks/tokimi-run.js"), b"// run\n").unwrap();
        let cfg = ContextTools {
            tokimi_dir: Some(tokimi_dir.to_string_lossy().into_owned()),
            otherskill: "otherskill".to_string(),
            ..ContextTools::default()
        };

        let a = acct("claude-two", Harness::Claude, "~/.claude-two");
        let exec = FakeExec::new();

        let after = prepare_account(&a, &host, &cfg, &exec).unwrap();
        assert!(after.is_ready(), "unexpected status: {after}");
        assert_eq!(check_account(&a, &host, &cfg), after);

        let settings = dir.path().join(".claude-two/settings.json");
        let first_bytes = std::fs::read(&settings).unwrap();
        let text = String::from_utf8(first_bytes.clone()).unwrap();
        for script in [
            "/tokimi-activate.js",
            "/tokimi-mode-tracker.js",
            "/tokimi-run.js",
            "/tokimi-compress-output.js",
        ] {
            assert!(
                text.contains(script),
                "missing hook {script} in settings.json: {text}"
            );
        }

        let second = prepare_account(&a, &host, &cfg, &exec).unwrap();
        assert!(second.is_ready());
        assert_eq!(std::fs::read(&settings).unwrap(), first_bytes);
    }

    fn create_global_otherskill_config(host: &HostEnv) -> PathBuf {
        let cfg_path = host.home.join(".config/otherskill/otherskill.config.json");
        std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
        std::fs::write(&cfg_path, b"{}\n").unwrap();
        cfg_path
    }

    fn otherskill_target_file(dir: &Path, harness: Harness, acct_dir: &str) -> PathBuf {
        let h = dir.join(acct_dir);
        match harness {
            Harness::Claude => h.join("settings.json"),
            Harness::Codex => h.join("hooks.json"),
            Harness::Opencode => h.join("config/opencode/plugins/otherskill.ts"),
            Harness::Agy => h.join(".gemini/config/hooks.json"),
        }
    }

    #[test]
    fn otherskill_uses_global_config_when_present_and_is_idempotent() {
        let (dir, host, cfg, _node, _otherskill) = setup_env();
        let global_cfg = create_global_otherskill_config(&host);
        let exec = FakeExec::new();

        let cases = [
            ("claude-cfg", Harness::Claude, ".claude-cfg"),
            ("codex-cfg", Harness::Codex, ".codex-cfg"),
            ("oc-cfg", Harness::Opencode, ".oc-cfg"),
            ("agy-cfg", Harness::Agy, ".agy-cfg"),
        ];

        for (name, harness, acct_dir) in cases {
            let a = acct(name, harness, &format!("~/{acct_dir}"));
            let st = prepare_account(&a, &host, &cfg, &exec).unwrap();
            assert!(st.is_ready(), "not ready for {name}: {st}");

            let target = otherskill_target_file(dir.path(), harness, acct_dir);
            let first_bytes = std::fs::read(&target).unwrap();
            let text = String::from_utf8(first_bytes.clone()).unwrap();

            match harness {
                Harness::Opencode => {
                    let expected = format!(
                        "\"--home\",\"{}\",\"--config\",\"{}\"",
                        host.home.display(),
                        global_cfg.display()
                    );
                    assert!(
                        text.contains(&expected),
                        "opencode plugin missing {expected}: {text}"
                    );
                }
                _ => {
                    let expected = format!("'--config' '{}'", global_cfg.display());
                    assert!(
                        text.contains(&expected),
                        "{name} hook missing {expected}: {text}"
                    );
                }
            }

            let second = prepare_account(&a, &host, &cfg, &exec).unwrap();
            assert!(second.is_ready(), "second prepare not ready for {name}");
            assert_eq!(
                std::fs::read(&target).unwrap(),
                first_bytes,
                "second prepare not byte-identical for {name}"
            );
        }
    }

    #[test]
    fn otherskill_omits_config_when_global_config_absent() {
        let (dir, host, cfg, _node, _otherskill) = setup_env();
        let exec = FakeExec::new();

        let cases = [
            ("claude-nocfg", Harness::Claude, ".claude-nocfg"),
            ("codex-nocfg", Harness::Codex, ".codex-nocfg"),
            ("oc-nocfg", Harness::Opencode, ".oc-nocfg"),
            ("agy-nocfg", Harness::Agy, ".agy-nocfg"),
        ];

        for (name, harness, acct_dir) in cases {
            let a = acct(name, harness, &format!("~/{acct_dir}"));
            let st = prepare_account(&a, &host, &cfg, &exec).unwrap();
            assert!(st.is_ready(), "not ready for {name}: {st}");

            let target = otherskill_target_file(dir.path(), harness, acct_dir);
            let text = std::fs::read_to_string(&target).unwrap();
            assert!(
                !text.contains("--config"),
                "{name} unexpectedly contains --config: {text}"
            );
        }
    }

    #[test]
    fn otherskill_updates_preexisting_entry_without_config_to_include_it() {
        let (dir, host, cfg, _node, _otherskill) = setup_env();
        let exec = FakeExec::new();

        let cases = [
            ("claude-upd", Harness::Claude, ".claude-upd"),
            ("codex-upd", Harness::Codex, ".codex-upd"),
            ("oc-upd", Harness::Opencode, ".oc-upd"),
            ("agy-upd", Harness::Agy, ".agy-upd"),
        ];

        for (name, harness, acct_dir) in cases {
            let a = acct(name, harness, &format!("~/{acct_dir}"));
            let before = prepare_account(&a, &host, &cfg, &exec).unwrap();
            assert!(before.is_ready(), "initial prepare failed for {name}");
            let target = otherskill_target_file(dir.path(), harness, acct_dir);
            assert!(
                !std::fs::read_to_string(&target)
                    .unwrap()
                    .contains("--config")
            );
        }

        let global_cfg = create_global_otherskill_config(&host);

        for (name, harness, acct_dir) in cases {
            let a = acct(name, harness, &format!("~/{acct_dir}"));
            let updated = prepare_account(&a, &host, &cfg, &exec).unwrap();
            assert!(
                updated.is_ready(),
                "updated prepare failed for {name}: {updated}"
            );
            assert_eq!(check_account(&a, &host, &cfg).otherskill, ToolState::Ok);

            let target = otherskill_target_file(dir.path(), harness, acct_dir);
            let text = std::fs::read_to_string(&target).unwrap();
            assert!(
                text.contains(&global_cfg.display().to_string()),
                "{name} missing global config after update: {text}"
            );
            if harness != Harness::Opencode {
                let marker = otherskill_marker(harness);
                assert_eq!(
                    text.matches(&marker).count(),
                    1,
                    "{name} expected exactly 1 entry, got: {text}"
                );
            }
        }
    }

    #[test]
    fn opencode_rewrite_leaves_file_unchanged_when_needle_missing() {
        let dir = tempfile::tempdir().unwrap();
        let host = test_host(dir.path(), Platform::Linux);
        create_global_otherskill_config(&host);
        let raw = "const args = [\"find\",\"--agent\",\"opencode\"];\n";
        let out = rewrite_opencode_plugin(raw, "/tmp/stage-xyz", &host).unwrap();
        assert_eq!(out, raw);
    }
}
