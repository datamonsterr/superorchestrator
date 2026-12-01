//! Pure edits of the harness config files that register (or unregister) our MCP server.
//! Each function takes the current file text and returns the new text, or `None` when
//! nothing needs to change. Only the `so` (and legacy `superorchestrator`) key is ever touched.

use anyhow::{Context, Result, anyhow};
use serde_json::{Map, Value, json};
use toml_edit::{Array, DocumentMut, Item, Table};

/// Key of our entry in every harness config.
pub const NAME: &str = "so";

/// Legacy key written by earlier releases. `install` removes a managed legacy entry when
/// writing `NAME`; `uninstall` removes both.
pub const LEGACY_NAME: &str = "superorchestrator";

fn is_managed_codex_entry(item: &Item) -> bool {
    item.as_table()
        .and_then(|t| t.get("args"))
        .and_then(Item::as_array)
        .is_some_and(|a| a.len() == 1 && a.get(0).and_then(|v| v.as_str()) == Some("mcp"))
}

/// Codex `config.toml`: `[mcp_servers.so]` with `command` and `args`.
pub fn codex_add(old: &str, exe: &str) -> Result<Option<String>> {
    let mut doc: DocumentMut = old.parse().context("not valid TOML")?;
    let servers = doc
        .entry("mcp_servers")
        .or_insert_with(|| {
            let mut t = Table::new();
            t.set_implicit(true);
            Item::Table(t)
        })
        .as_table_mut()
        .ok_or_else(|| anyhow!("`mcp_servers` is not a table"))?;
    let removed_legacy = servers.get(LEGACY_NAME).is_some_and(is_managed_codex_entry)
        && servers.remove(LEGACY_NAME).is_some();
    let entry = servers
        .entry(NAME)
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_mut()
        .ok_or_else(|| anyhow!("`mcp_servers.{NAME}` is not a table"))?;
    let same_command = entry.get("command").and_then(Item::as_str) == Some(exe);
    let same_args = entry
        .get("args")
        .and_then(Item::as_array)
        .is_some_and(|a| a.len() == 1 && a.get(0).and_then(|v| v.as_str()) == Some("mcp"));
    let startup = i64::try_from(so_core::CODEX_STARTUP_TIMEOUT_SECS)
        .context("Codex startup timeout exceeds TOML integer range")?;
    let timeout =
        i64::try_from(so_core::MAX_WAIT.as_secs() + so_core::CODEX_TOOL_TIMEOUT_MARGIN_SECS)
            .context("Codex tool timeout exceeds TOML integer range")?;
    let same_startup = entry.get("startup_timeout_sec").and_then(Item::as_integer) == Some(startup);
    let same_timeout = entry.get("tool_timeout_sec").and_then(Item::as_integer) == Some(timeout);
    let env_vars = entry.get("env_vars").and_then(Item::as_array);
    if entry.contains_key("env_vars") && env_vars.is_none() {
        return Err(anyhow!("`mcp_servers.{NAME}.env_vars` is not an array"));
    }
    let same_env_vars = env_vars.is_some_and(|a| {
        so_core::CODEX_MCP_ENV_VARS
            .iter()
            .all(|required| a.iter().any(|item| item.as_str() == Some(required)))
    });
    if !removed_legacy && same_command && same_args && same_startup && same_timeout && same_env_vars
    {
        return Ok(None);
    }
    if !same_command {
        set_codex_value(entry, "command", toml_edit::Value::from(exe));
    }
    let mut args = Array::new();
    args.push("mcp");
    if !same_args {
        set_codex_value(entry, "args", toml_edit::Value::Array(args));
    }
    for (key, number) in [
        ("startup_timeout_sec", startup),
        ("tool_timeout_sec", timeout),
    ] {
        if entry.get(key).and_then(Item::as_integer) != Some(number) {
            set_codex_value(entry, key, toml_edit::Value::from(number));
        }
    }
    if !same_env_vars {
        let mut env_vars = entry
            .get("env_vars")
            .and_then(Item::as_array)
            .cloned()
            .unwrap_or_default();
        for var in so_core::CODEX_MCP_ENV_VARS {
            if !env_vars.iter().any(|item| item.as_str() == Some(var)) {
                env_vars.push(*var);
            }
        }
        set_codex_value(entry, "env_vars", toml_edit::Value::Array(env_vars));
    }
    Ok(Some(doc.to_string()))
}

fn set_codex_value(entry: &mut Table, key: &str, mut replacement: toml_edit::Value) {
    if let Some(decor) = entry
        .get(key)
        .and_then(Item::as_value)
        .map(|v| v.decor().clone())
    {
        *replacement.decor_mut() = decor;
    }
    entry[key] = Item::Value(replacement);
}

pub fn codex_remove(old: &str) -> Result<Option<String>> {
    let mut doc: DocumentMut = old.parse().context("not valid TOML")?;
    let Some(servers) = doc.get_mut("mcp_servers").and_then(Item::as_table_mut) else {
        return Ok(None);
    };
    let removed_new = servers.remove(NAME).is_some();
    let removed_legacy = servers.remove(LEGACY_NAME).is_some();
    if !removed_new && !removed_legacy {
        return Ok(None);
    }
    Ok(Some(doc.to_string()))
}

/// Removes `[mcp_servers.<key>]`, leaving every other server alone.
pub fn codex_remove_key(old: &str, key: &str) -> Result<Option<String>> {
    let mut doc: DocumentMut = old.parse().context("not valid TOML")?;
    let Some(servers) = doc.get_mut("mcp_servers").and_then(Item::as_table_mut) else {
        return Ok(None);
    };
    if servers.remove(key).is_none() {
        return Ok(None);
    }
    Ok(Some(doc.to_string()))
}

/// Which JSON config shape to write.
#[derive(Debug, Clone, Copy)]
pub enum JsonKind {
    /// `opencode.json`: `mcp.superorchestrator = { type, command: [exe, "mcp"], enabled }`.
    Opencode,
    /// agy `config/mcp_config.json`: `mcpServers.superorchestrator = { command, args, disabled }`.
    Agy,
}

impl JsonKind {
    fn parent(self) -> &'static str {
        match self {
            Self::Opencode => "mcp",
            Self::Agy => "mcpServers",
        }
    }

    fn entry(self, exe: &str) -> Value {
        match self {
            Self::Opencode => json!({ "type": "local", "command": [exe, "mcp"], "enabled": true }),
            Self::Agy => json!({ "command": exe, "args": ["mcp"], "disabled": false }),
        }
    }

    fn is_managed_entry(self, value: &Value) -> bool {
        match self {
            Self::Opencode => value
                .get("command")
                .and_then(Value::as_array)
                .is_some_and(|a| a.len() == 2 && a.get(1).and_then(Value::as_str) == Some("mcp")),
            Self::Agy => value.get("args") == Some(&json!(["mcp"])),
        }
    }
}

fn parse_object(old: &str) -> Result<Map<String, Value>> {
    if old.trim().is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_str(old).context("not valid JSON")? {
        Value::Object(m) => Ok(m),
        _ => Err(anyhow!("top level is not a JSON object")),
    }
}

fn render(root: Map<String, Value>) -> Result<String> {
    let mut s = serde_json::to_string_pretty(&Value::Object(root))?;
    s.push('\n');
    Ok(s)
}

pub fn json_add(old: &str, kind: JsonKind, exe: &str) -> Result<Option<String>> {
    let mut root = parse_object(old)?;
    let parent = root
        .entry(kind.parent())
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| anyhow!("`{}` is not an object", kind.parent()))?;
    let removed_legacy = parent
        .get(LEGACY_NAME)
        .is_some_and(|v| kind.is_managed_entry(v))
        && parent.shift_remove(LEGACY_NAME).is_some();
    let want = kind.entry(exe);
    match parent.get_mut(NAME) {
        // Keep keys the user added to our entry; only the ones we own must match.
        Some(Value::Object(have)) => {
            let Value::Object(want) = want else {
                unreachable!("entries are objects")
            };
            let mut changed = removed_legacy;
            for (k, v) in want {
                if have.get(&k) != Some(&v) {
                    have.insert(k, v);
                    changed = true;
                }
            }
            if !changed {
                return Ok(None);
            }
        }
        _ => {
            parent.insert(NAME.to_string(), want);
        }
    }
    render(root).map(Some)
}

pub fn json_remove(old: &str, kind: JsonKind) -> Result<Option<String>> {
    let mut root = parse_object(old)?;
    let Some(parent) = root.get_mut(kind.parent()).and_then(Value::as_object_mut) else {
        return Ok(None);
    };
    let removed_new = parent.shift_remove(NAME).is_some();
    let removed_legacy = parent.shift_remove(LEGACY_NAME).is_some();
    if !removed_new && !removed_legacy {
        return Ok(None);
    }
    if parent.is_empty() {
        root.shift_remove(kind.parent());
    }
    render(root).map(Some)
}

/// Removes the server entry `key`, leaving every other server alone.
pub fn json_remove_key(old: &str, kind: JsonKind, key: &str) -> Result<Option<String>> {
    let mut root = parse_object(old)?;
    let Some(parent) = root.get_mut(kind.parent()).and_then(Value::as_object_mut) else {
        return Ok(None);
    };
    if parent.shift_remove(key).is_none() {
        return Ok(None);
    }
    if parent.is_empty() {
        root.shift_remove(kind.parent());
    }
    render(root).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = "/opt/so \"x\"/so";

    #[test]
    fn codex_add_preserves_comments_and_other_servers_and_is_idempotent() {
        let old = "# my config\nmodel = \"x\"\n\n[mcp_servers.other]\ncommand = \"o\" # keep\n";
        let new = codex_add(old, EXE).unwrap().unwrap();
        assert!(new.contains("# my config"));
        assert!(new.contains("command = \"o\" # keep"));
        assert!(new.contains("[mcp_servers.so]"));
        let doc: DocumentMut = new.parse().unwrap();
        assert_eq!(doc["mcp_servers"]["so"]["command"].as_str(), Some(EXE));
        assert_eq!(codex_add(&new, EXE).unwrap(), None);
        let back = codex_remove(&new).unwrap().unwrap();
        assert!(back.contains("[mcp_servers.other]"));
        assert!(!back.contains("[mcp_servers.so]"));
        assert_eq!(codex_remove(&back).unwrap(), None);
    }

    #[test]
    fn codex_roundtrip_on_empty_file_leaves_no_residue() {
        let new = codex_add("", EXE).unwrap().unwrap();
        assert_eq!(codex_remove(&new).unwrap().unwrap().trim(), "");
    }

    #[test]
    fn codex_updates_a_stale_path_and_keeps_extra_keys() {
        let old = "[mcp_servers.so]\ncommand = \"/old\"\nargs = [\"mcp\"]\nenv = { A = \"1\" }\n";
        let new = codex_add(old, "/new").unwrap().unwrap();
        assert!(new.contains("command = \"/new\""));
        assert!(new.contains("env = { A = \"1\" }"));
    }

    #[test]
    fn codex_add_creates_env_vars() {
        let new = codex_add("", EXE).unwrap().unwrap();
        let doc: DocumentMut = new.parse().unwrap();
        assert_eq!(
            doc["mcp_servers"][NAME]["env_vars"]
                .as_array()
                .unwrap()
                .get(0)
                .unwrap()
                .as_str(),
            Some("XDG_RUNTIME_DIR")
        );
    }

    #[test]
    fn codex_add_appends_env_var_and_keeps_other_entries_and_formatting() {
        let old = "[mcp_servers.so]\ncommand = \"/old\"\nenv_vars = [ \"KEEP\" ] # preserve\n";
        let new = codex_add(old, EXE).unwrap().unwrap();
        assert!(new.contains("\"KEEP\""));
        assert!(new.contains("\"XDG_RUNTIME_DIR\""));
        assert!(new.contains("# preserve"));
    }

    #[test]
    fn codex_add_is_idempotent_with_env_vars() {
        let new = codex_add("", EXE).unwrap().unwrap();
        assert_eq!(codex_add(&new, EXE).unwrap(), None);
    }

    #[test]
    fn codex_add_errors_when_env_vars_is_not_an_array() {
        let err = codex_add("[mcp_servers.so]\nenv_vars = \"bad\"\n", EXE).unwrap_err();
        assert!(err.to_string().contains("env_vars"));
    }

    #[test]
    fn codex_and_json_add_remove_managed_legacy_entry_only() {
        let legacy_codex = "[mcp_servers.superorchestrator]\ncommand = \"/old/superorchestrator\"\nargs = [\"mcp\"]\n";
        let updated = codex_add(legacy_codex, EXE).unwrap().unwrap();
        let doc: DocumentMut = updated.parse().unwrap();
        assert!(doc["mcp_servers"].get(LEGACY_NAME).is_none());
        assert_eq!(doc["mcp_servers"][NAME]["command"].as_str(), Some(EXE));

        // Unmanaged legacy entry (no `args = ["mcp"]`) is left alone by add.
        let custom_codex = "[mcp_servers.superorchestrator]\ncommand = \"custom\"\n";
        let updated_custom = codex_add(custom_codex, EXE).unwrap().unwrap();
        let doc_custom: DocumentMut = updated_custom.parse().unwrap();
        assert_eq!(
            doc_custom["mcp_servers"][LEGACY_NAME]["command"].as_str(),
            Some("custom")
        );

        // JSON (Opencode & Agy): managed legacy entry is removed on add.
        let legacy_agy =
            r#"{"mcpServers":{"superorchestrator":{"command":"/old","args":["mcp"]}}}"#;
        let updated_agy = json_add(legacy_agy, JsonKind::Agy, EXE).unwrap().unwrap();
        let v_agy: Value = serde_json::from_str(&updated_agy).unwrap();
        assert!(v_agy["mcpServers"].get(LEGACY_NAME).is_none());
        assert_eq!(v_agy["mcpServers"][NAME]["command"], EXE);

        let legacy_oc = r#"{"mcp":{"superorchestrator":{"type":"local","command":["/old","mcp"],"enabled":true}}}"#;
        let updated_oc = json_add(legacy_oc, JsonKind::Opencode, EXE)
            .unwrap()
            .unwrap();
        let v_oc: Value = serde_json::from_str(&updated_oc).unwrap();
        assert!(v_oc["mcp"].get(LEGACY_NAME).is_none());
        assert_eq!(v_oc["mcp"][NAME]["command"], json!([EXE, "mcp"]));
    }

    #[test]
    fn json_add_remove_opencode_preserves_other_keys() {
        let old = r#"{"model":"m","mcp":{"ctx":{"type":"remote","url":"u"}}}"#;
        let new = json_add(old, JsonKind::Opencode, "/x/so").unwrap().unwrap();
        let v: Value = serde_json::from_str(&new).unwrap();
        assert_eq!(v["model"], "m");
        assert_eq!(v["mcp"]["ctx"]["url"], "u");
        assert_eq!(
            v["mcp"][NAME],
            json!({"type":"local","command":["/x/so","mcp"],"enabled":true})
        );
        // Key order of existing keys is kept.
        assert!(new.find("\"model\"") < new.find("\"mcp\""));
        assert_eq!(json_add(&new, JsonKind::Opencode, "/x/so").unwrap(), None);
        let back: Value =
            serde_json::from_str(&json_remove(&new, JsonKind::Opencode).unwrap().unwrap()).unwrap();
        assert!(back["mcp"].get(NAME).is_none());
        assert_eq!(back["mcp"]["ctx"]["url"], "u");
    }

    #[test]
    fn json_agy_creates_and_removes_empty_parent() {
        let new = json_add("", JsonKind::Agy, "/x/so").unwrap().unwrap();
        let v: Value = serde_json::from_str(&new).unwrap();
        assert_eq!(v["mcpServers"][NAME]["args"], json!(["mcp"]));
        let back = json_remove(&new, JsonKind::Agy).unwrap().unwrap();
        assert_eq!(serde_json::from_str::<Value>(&back).unwrap(), json!({}));
    }

    #[test]
    fn invalid_files_are_errors_not_overwritten() {
        assert!(json_add("{ nope", JsonKind::Agy, "/x").is_err());
        assert!(codex_add("= bad", "/x").is_err());
        assert!(json_add("[1]", JsonKind::Agy, "/x").is_err());
    }
}
