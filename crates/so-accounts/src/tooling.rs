//! Idempotent JSON hook writers for context tools (tokimi and OtherSkill).

use std::io::ErrorKind;
use std::path::Path;

use serde_json::{Map, Value};

use crate::error::{AccountsError, Result};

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
}
