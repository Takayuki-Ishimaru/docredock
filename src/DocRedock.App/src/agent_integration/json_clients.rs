use serde_json::{Map, Value};

use super::{Change, Decision, Operation, State};

type JsonMap = Map<String, Value>;

fn decision(state: State, change: Change, detail: Option<&str>) -> Decision {
    Decision {
        state,
        change,
        detail: detail.map(str::to_string),
    }
}

fn keep(state: State, detail: Option<&str>) -> Decision {
    decision(state, Change::Keep, detail)
}

fn error(detail: String) -> Decision {
    keep(State::Error, Some(&detail))
}

fn parse_object(existing: Option<&str>) -> Result<(JsonMap, bool), Decision> {
    let text = match existing {
        None => return Ok((JsonMap::new(), false)),
        Some(text) => text,
    };
    if text.trim().is_empty() {
        return Ok((JsonMap::new(), false));
    }
    let ends_nl = text.ends_with('\n');
    let value: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(_) => return Err(error("Cannot parse the file: not valid JSON.".to_string())),
    };
    match value {
        Value::Object(map) => Ok((map, ends_nl)),
        _ => Err(error(
            "Cannot parse the file: the top level of the file is not an object.".to_string(),
        )),
    }
}

fn to_text(root: &JsonMap, ends_nl: bool) -> String {
    let mut text = serde_json::to_string_pretty(&Value::Object(root.clone()))
        .unwrap_or_else(|_| "{}".to_string());
    if ends_nl {
        text.push('\n');
    }
    text
}

fn child_object<'a>(root: &'a JsonMap, key: &str) -> Result<Option<&'a JsonMap>, String> {
    match root.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(map)) => Ok(Some(map)),
        Some(_) => Err(format!("Cannot parse the file: '{key}' is not an object.")),
    }
}

fn child_object_mut<'a>(
    root: &'a mut JsonMap,
    key: &str,
) -> Result<Option<&'a mut JsonMap>, String> {
    match root.get_mut(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(_)) => Ok(root.get_mut(key).and_then(Value::as_object_mut)),
        Some(_) => Err(format!("Cannot parse the file: '{key}' is not an object.")),
    }
}

fn as_str(value: &Value) -> Option<&str> {
    value.as_str()
}

fn same_path(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

fn known_cli_name(path: &str) -> bool {
    let name = path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(
        name.as_str(),
        "docredock"
            | "docredock.exe"
            | "docredock.cmd"
            | "docredock.cli"
            | "docredock.cli.exe"
            | "docredock-rust"
            | "docredock-rust.exe"
    )
}

fn is_owned_hook_command(command: &str, client: &str) -> bool {
    let command = command.trim();
    let command = command
        .strip_prefix("powershell.exe -NoProfile -NonInteractive -Command \"")
        .and_then(|command| command.strip_suffix('"'))
        .unwrap_or(command);
    let suffix = format!(" hook {client}");
    let Some(program) = command.strip_suffix(&suffix) else {
        return false;
    };
    let program = program.strip_prefix("& ").unwrap_or(program);
    let path = program
        .strip_prefix('"')
        .and_then(|program| program.strip_suffix('"'))
        .filter(|program| !program.contains('"'))
        .or_else(|| {
            program
                .strip_prefix('\'')
                .and_then(|program| program.strip_suffix('\''))
                .filter(|program| !program.contains('\''))
        })
        .or_else(|| (!program.chars().any(char::is_whitespace)).then_some(program));
    path.is_some_and(known_cli_name)
}

const SERVER_NAME: &str = "docredock";
const CONFLICT_MCP: &str =
    "An mcpServers entry named docredock exists that DocRedock did not write; it was left alone.";
const RETIRED_HOOK: &str = "Retired restrictive hook; direct source inspection is allowed. Run docredock agents install (or uninstall) to remove it.";
const RULE: &str = "mcp__docredock__*";
const DENY_ASK_PRESENT: &str = "A permissions.deny or permissions.ask rule for the docredock tools takes precedence over this rule.";
const DENY_ASK_CONFLICT: &str = "A permissions.deny or permissions.ask rule for the docredock tools exists that DocRedock did not write; it was left alone.";

fn expected_server(cli: &str, copilot: bool) -> Value {
    let mut entry = JsonMap::new();
    entry.insert("type".into(), Value::String("stdio".into()));
    entry.insert("command".into(), Value::String(cli.into()));
    entry.insert("args".into(), Value::Array(vec!["mcp".into()]));
    if copilot {
        entry.insert("tools".into(), Value::Array(vec!["*".into()]));
    } else {
        entry.insert("env".into(), Value::Object(JsonMap::new()));
    }
    Value::Object(entry)
}

fn server_is_ours(entry: &Value, cli: &str, copilot: bool) -> bool {
    let Some(entry) = entry.as_object() else {
        return false;
    };
    let command_is_known = entry
        .get("command")
        .and_then(Value::as_str)
        .is_some_and(|path| known_cli_name(path) || same_path(path, cli));
    command_is_known
        && entry.get("args") == Some(&serde_json::json!(["mcp"]))
        && entry.get("type").is_none_or(|value| value == "stdio")
        && entry.iter().all(|(name, value)| match name.as_str() {
            "command" | "args" | "type" => true,
            "env" => !copilot && value.as_object().is_some_and(|env| env.is_empty()),
            "tools" => copilot && value == &serde_json::json!(["*"]),
            _ => false,
        })
}

fn server_is_current(entry: &Value, cli: &str, copilot: bool) -> bool {
    if copilot {
        return entry == &expected_server(cli, true);
    }
    let entry = match entry.as_object() {
        Some(entry) => entry,
        None => return false,
    };
    matches!(entry.get("command").and_then(as_str), Some(command) if same_path(command, cli))
        && entry.get("args") == Some(&Value::Array(vec!["mcp".into()]))
}

fn mcp_inspect(
    root: &JsonMap,
    cli: &str,
    copilot: bool,
) -> Result<(State, Option<String>), String> {
    let servers = child_object(root, "mcpServers")?;
    let entry = match servers.and_then(|servers| servers.get(SERVER_NAME)) {
        None => return Ok((State::Missing, None)),
        Some(entry) => entry,
    };
    if !server_is_ours(entry, cli, copilot) {
        return Ok((State::Conflict, Some(CONFLICT_MCP.to_string())));
    }
    let state = if server_is_current(entry, cli, copilot) {
        State::Installed
    } else {
        State::Outdated
    };
    Ok((state, None))
}

fn mcp_apply(root: &mut JsonMap, cli: &str, copilot: bool) -> Result<(), String> {
    if child_object_mut(root, "mcpServers")?.is_none() {
        root.insert("mcpServers".into(), Value::Object(JsonMap::new()));
    }
    let servers = root
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .unwrap();
    servers.insert(SERVER_NAME.into(), expected_server(cli, copilot));
    Ok(())
}

fn mcp_remove(root: &mut JsonMap) -> Result<(), String> {
    if let Some(servers) = child_object_mut(root, "mcpServers")? {
        servers.remove(SERVER_NAME);
        if servers.is_empty() {
            root.remove("mcpServers");
        }
    }
    Ok(())
}

pub(super) fn mcp_server(
    existing: Option<&str>,
    cli: &str,
    operation: Operation,
    copilot: bool,
) -> Decision {
    let (mut root, ends_nl) = match parse_object(existing) {
        Ok(parsed) => parsed,
        Err(decision) => return decision,
    };
    let (state, detail) = match mcp_inspect(&root, cli, copilot) {
        Ok(found) => found,
        Err(message) => return error(message),
    };
    match operation {
        Operation::Status => keep(state, detail.as_deref()),
        Operation::Install => match state {
            State::Missing | State::Outdated => {
                if let Err(message) = mcp_apply(&mut root, cli, copilot) {
                    return error(message);
                }
                decision(
                    State::Installed,
                    Change::Write(to_text(&root, existing.is_none() || ends_nl)),
                    None,
                )
            }
            State::Installed | State::Conflict | State::Error => {
                decision(state, Change::Keep, detail.as_deref())
            }
        },
        Operation::Uninstall => match state {
            State::Missing | State::Conflict | State::Error => {
                decision(state, Change::Keep, detail.as_deref())
            }
            State::Installed | State::Outdated => {
                if let Err(message) = mcp_remove(&mut root) {
                    return error(message);
                }
                let change = if root.is_empty() {
                    Change::Delete
                } else {
                    Change::Write(to_text(&root, existing.is_none() || ends_nl))
                };
                decision(State::Missing, change, None)
            }
        },
    }
}

fn handler_is_ours(entry: &Value, client: &str) -> bool {
    let entry = match entry.as_object() {
        Some(entry) => entry,
        None => return false,
    };
    match entry.get("type") {
        None | Some(Value::Null) => {}
        Some(kind) => match as_str(kind) {
            Some("command") => {}
            _ => return false,
        },
    }
    owned_commands(
        entry,
        &["command", "commandWindows", "bash", "powershell"],
        client,
    )
}

fn owned_commands(entry: &JsonMap, fields: &[&str], client: &str) -> bool {
    let mut found = false;
    for value in fields.iter().filter_map(|field| entry.get(*field)) {
        if !value
            .as_str()
            .is_some_and(|command| is_owned_hook_command(command, client))
        {
            return false;
        }
        found = true;
    }
    found
}

fn pre_tool_use(root: &JsonMap) -> Result<Option<&Vec<Value>>, String> {
    let hooks = match child_object(root, "hooks")? {
        None => return Ok(None),
        Some(hooks) => hooks,
    };
    match hooks.get("PreToolUse") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(list)) => Ok(Some(list)),
        Some(_) => Err("Cannot parse the file: hooks.PreToolUse is not an array.".to_string()),
    }
}

fn hook_inspect(root: &JsonMap, client: &str) -> Result<(State, Option<String>), String> {
    let list = match pre_tool_use(root)? {
        None => return Ok((State::Missing, None)),
        Some(list) => list,
    };
    for group in list.iter().filter_map(Value::as_object) {
        if let Some(Value::Array(handlers)) = group.get("hooks") {
            if handlers
                .iter()
                .any(|handler| handler_is_ours(handler, client))
            {
                return Ok((State::Outdated, Some(RETIRED_HOOK.to_string())));
            }
        }
    }
    Ok((State::Missing, None))
}

fn hook_remove(root: &mut JsonMap, client: &str) -> Result<(), String> {
    if pre_tool_use(root)?.is_none() {
        return Ok(());
    }
    let hooks = root
        .get_mut("hooks")
        .and_then(Value::as_object_mut)
        .unwrap();
    let list = match hooks.remove("PreToolUse") {
        Some(Value::Array(list)) => list,
        Some(other) => {
            hooks.insert("PreToolUse".into(), other);
            return Ok(());
        }
        None => return Ok(()),
    };
    let mut kept = Vec::new();
    for group in list {
        let mut group = match group {
            Value::Object(group) => group,
            other => {
                kept.push(other);
                continue;
            }
        };
        let plain_group = group
            .keys()
            .all(|key| matches!(key.as_str(), "hooks" | "matcher"));
        if let Some(Value::Array(handlers)) = group.get_mut("hooks") {
            let had_handlers = !handlers.is_empty();
            handlers.retain(|handler| !handler_is_ours(handler, client));
            if had_handlers && handlers.is_empty() && plain_group {
                continue;
            }
        }
        kept.push(Value::Object(group));
    }
    if !kept.is_empty() {
        hooks.insert("PreToolUse".into(), Value::Array(kept));
    }
    if hooks.is_empty() {
        root.remove("hooks");
    }
    Ok(())
}

fn permission_list<'a>(root: &'a JsonMap, key: &str) -> Result<Option<&'a Vec<Value>>, String> {
    let permissions = match child_object(root, "permissions")? {
        None => return Ok(None),
        Some(permissions) => permissions,
    };
    match permissions.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(list)) => Ok(Some(list)),
        Some(_) => Err(format!(
            "Cannot parse the file: permissions.{key} is not an array."
        )),
    }
}

fn overrides(rule: &str) -> bool {
    rule == SERVER_NAME || rule.starts_with("mcp__docredock__")
}

fn list_has(list: Option<&Vec<Value>>, matches: impl Fn(&str) -> bool) -> bool {
    list.is_some_and(|list| list.iter().filter_map(as_str).any(matches))
}

fn allow_inspect(root: &JsonMap) -> Result<(State, Option<String>), String> {
    let allow = permission_list(root, "allow")?;
    let deny = list_has(permission_list(root, "deny")?, overrides);
    let ask = list_has(permission_list(root, "ask")?, overrides);
    if list_has(allow, |rule| rule == RULE) {
        let detail = if deny || ask {
            Some(DENY_ASK_PRESENT.to_string())
        } else {
            None
        };
        return Ok((State::Installed, detail));
    }
    if deny || ask {
        return Ok((State::Conflict, Some(DENY_ASK_CONFLICT.to_string())));
    }
    Ok((State::Missing, None))
}

fn allow_apply(root: &mut JsonMap) -> Result<(), String> {
    permission_list(root, "allow")?;
    if child_object_mut(root, "permissions")?.is_none() {
        root.insert("permissions".into(), Value::Object(JsonMap::new()));
    }
    let permissions = root
        .get_mut("permissions")
        .and_then(Value::as_object_mut)
        .unwrap();
    let allow = permissions.entry("allow").or_insert(Value::Null);
    match allow {
        Value::Null => *allow = Value::Array(vec![Value::String(RULE.into())]),
        Value::Array(list) => {
            if !list.iter().any(|rule| as_str(rule) == Some(RULE)) {
                list.push(Value::String(RULE.into()));
            }
        }
        _ => return Err("Cannot parse the file: permissions.allow is not an array.".to_string()),
    }
    Ok(())
}

fn allow_remove(root: &mut JsonMap) -> Result<(), String> {
    if permission_list(root, "allow")?.is_none() {
        return Ok(());
    }
    let permissions = root
        .get_mut("permissions")
        .and_then(Value::as_object_mut)
        .unwrap();
    if let Some(Value::Array(list)) = permissions.get_mut("allow") {
        list.retain(|rule| as_str(rule) != Some(RULE));
        if list.is_empty() {
            permissions.remove("allow");
        }
    }
    if permissions.is_empty() {
        root.remove("permissions");
    }
    Ok(())
}

pub(super) fn claude_settings(
    existing: Option<&str>,
    operation: Operation,
    auto_approve: Option<bool>,
) -> (Decision, Decision) {
    let (root, ends_nl) = match parse_object(existing) {
        Ok(parsed) => parsed,
        Err(decision) => return (decision.clone(), decision),
    };
    let (hook_state, hook_detail) = match hook_inspect(&root, "claude") {
        Ok(found) => found,
        Err(message) => return (error(message.clone()), error(message)),
    };
    let (allow_state, allow_detail) = match allow_inspect(&root) {
        Ok(found) => found,
        Err(message) => return (error(message.clone()), error(message)),
    };
    let hook_wanted = matches!(operation, Operation::Install | Operation::Uninstall)
        && hook_state == State::Outdated;
    let allow_wanted = match operation {
        Operation::Status => false,
        Operation::Install => match auto_approve {
            Some(true) => matches!(allow_state, State::Missing | State::Outdated),
            Some(false) => matches!(allow_state, State::Installed | State::Outdated),
            None => false,
        },
        Operation::Uninstall => matches!(allow_state, State::Installed | State::Outdated),
    };
    let allow_removes = operation == Operation::Uninstall
        || (operation == Operation::Install && auto_approve == Some(false));
    let allow = if allow_wanted {
        let mut scratch = root.clone();
        let outcome = if allow_removes {
            allow_remove(&mut scratch).map(|()| State::Missing)
        } else {
            allow_apply(&mut scratch).map(|()| State::Installed)
        };
        match outcome {
            Ok(state) => decision(
                state,
                Change::Write(to_text(&scratch, existing.is_none() || ends_nl)),
                None,
            ),
            Err(message) => error(message),
        }
    } else {
        keep(allow_state, allow_detail.as_deref())
    };
    let mut merged = root.clone();
    let mut changed = false;
    if hook_wanted {
        if let Err(message) = hook_remove(&mut merged, "claude") {
            return (error(message), allow);
        }
        changed = true;
    }
    if allow_wanted {
        let outcome = if allow_removes {
            allow_remove(&mut merged)
        } else {
            allow_apply(&mut merged)
        };
        if let Err(message) = outcome {
            return (error(message), allow);
        }
        changed = true;
    }
    let merged_change = if changed {
        if merged.is_empty() {
            Change::Delete
        } else {
            Change::Write(to_text(&merged, existing.is_none() || ends_nl))
        }
    } else {
        Change::Keep
    };
    let hook = if hook_wanted {
        decision(State::Missing, merged_change, None)
    } else {
        decision(hook_state, merged_change, hook_detail.as_deref())
    };
    (hook, allow)
}

pub(super) fn codex_hooks(existing: Option<&str>, operation: Operation) -> Decision {
    let (mut root, ends_nl) = match parse_object(existing) {
        Ok(parsed) => parsed,
        Err(decision) => return decision,
    };
    let (state, detail) = match hook_inspect(&root, "codex") {
        Ok(found) => found,
        Err(message) => return error(message),
    };
    if operation == Operation::Status || state != State::Outdated {
        return keep(state, detail.as_deref());
    }
    if let Err(message) = hook_remove(&mut root, "codex") {
        return error(message);
    }
    let change = if root.is_empty() {
        Change::Delete
    } else {
        Change::Write(to_text(&root, existing.is_none() || ends_nl))
    };
    decision(State::Missing, change, None)
}

fn bash_quote(path: &str, windows: bool) -> String {
    let path = if windows {
        path.replace('\\', "/")
    } else {
        path.replace('\\', "\\\\")
    };
    let path = path
        .replace('"', "\\\"")
        .replace('$', "\\$")
        .replace('`', "\\`");
    format!("\"{path}\"")
}

fn powershell_quote(path: &str) -> String {
    let path = path
        .replace('`', "``")
        .replace('"', "`\"")
        .replace('$', "`$");
    format!("\"{path}\"")
}

fn approve_text(cli: &str, windows: bool) -> String {
    let mut handler = JsonMap::new();
    handler.insert("type".into(), Value::String("command".into()));
    handler.insert(
        "bash".into(),
        Value::String(format!("{} hook copilot-approve", bash_quote(cli, windows))),
    );
    handler.insert(
        "powershell".into(),
        Value::String(format!("& {} hook copilot-approve", powershell_quote(cli))),
    );
    handler.insert("timeoutSec".into(), Value::from(10));
    let mut hooks = JsonMap::new();
    hooks.insert(
        "permissionRequest".into(),
        Value::Array(vec![Value::Object(handler)]),
    );
    let mut root = JsonMap::new();
    root.insert("version".into(), Value::from(1));
    root.insert("hooks".into(), Value::Object(hooks));
    let mut text = serde_json::to_string_pretty(&Value::Object(root)).unwrap();
    text.push('\n');
    text
}

fn owned_approval(value: &Value) -> bool {
    let (Some(root), Some(hooks), Some(handlers)) = (
        value.as_object(),
        value["hooks"].as_object(),
        value["hooks"]["permissionRequest"].as_array(),
    ) else {
        return false;
    };
    let [handler] = handlers.as_slice() else {
        return false;
    };
    root.len() == 2
        && value["version"] == 1
        && hooks.len() == 1
        && handler.as_object().is_some_and(|object| object.len() == 4)
        && handler["type"] == "command"
        && handler["timeoutSec"].as_u64().is_some()
        && ["bash", "powershell"].iter().all(|key| {
            handler[*key]
                .as_str()
                .is_some_and(|command| is_owned_hook_command(command, "copilot-approve"))
        })
}

pub(super) fn copilot_approval(
    existing: Option<&str>,
    cli: &str,
    operation: Operation,
    auto_approve: Option<bool>,
    windows: bool,
) -> Decision {
    let expected = approve_text(cli, windows);
    let state = match existing {
        None => State::Missing,
        Some(text) => {
            let Ok(old) = serde_json::from_str::<Value>(text) else {
                return keep(
                    State::Error,
                    Some("Cannot parse the Copilot approval hook."),
                );
            };
            let new = serde_json::from_str::<Value>(&expected).expect("generated approval JSON");
            if old == new {
                State::Installed
            } else if owned_approval(&old) {
                State::Outdated
            } else {
                return keep(
                    State::Conflict,
                    Some("The existing Copilot approval hook is not a DocRedock configuration."),
                );
            }
        }
    };
    match operation {
        Operation::Status => keep(state, None),
        Operation::Install => {
            if auto_approve == Some(false) {
                return if state == State::Missing {
                    keep(State::Missing, None)
                } else {
                    decision(State::Missing, Change::Delete, None)
                };
            }
            let write = match auto_approve {
                Some(true) => state != State::Installed,
                None => state == State::Outdated,
                Some(false) => false,
            };
            if write {
                decision(State::Installed, Change::Write(expected), None)
            } else {
                keep(state, None)
            }
        }
        Operation::Uninstall => {
            if state == State::Missing {
                keep(State::Missing, None)
            } else {
                decision(State::Missing, Change::Delete, None)
            }
        }
    }
}

fn legacy_owned(entry: &Value) -> bool {
    let entry = match entry.as_object() {
        Some(entry) => entry,
        None => return false,
    };
    owned_commands(entry, &["bash", "powershell", "command"], "copilot")
}

fn legacy_inspect(root: &JsonMap) -> Result<(State, Option<String>), String> {
    let hooks = match child_object(root, "hooks")? {
        None => return Ok((State::Missing, None)),
        Some(hooks) => hooks,
    };
    match hooks.get("preToolUse") {
        None | Some(Value::Null) => Ok((State::Missing, None)),
        Some(Value::Array(list)) => {
            if list.iter().any(legacy_owned) {
                Ok((State::Outdated, Some(RETIRED_HOOK.to_string())))
            } else {
                Ok((State::Missing, None))
            }
        }
        Some(_) => Err("Cannot parse the file: hooks.preToolUse is not an array.".to_string()),
    }
}

pub(super) fn copilot_legacy_hook(existing: Option<&str>, operation: Operation) -> Decision {
    let (mut root, ends_nl) = match parse_object(existing) {
        Ok(parsed) => parsed,
        Err(decision) => return decision,
    };
    let (state, detail) = match legacy_inspect(&root) {
        Ok(found) => found,
        Err(message) => return error(message),
    };
    if operation == Operation::Status || state != State::Outdated {
        return keep(state, detail.as_deref());
    }
    let hooks = root
        .get_mut("hooks")
        .and_then(Value::as_object_mut)
        .unwrap();
    if let Some(Value::Array(list)) = hooks.get_mut("preToolUse") {
        list.retain(|entry| !legacy_owned(entry));
        if list.is_empty() {
            hooks.remove("preToolUse");
        }
    }
    if hooks.is_empty() {
        root.remove("hooks");
    }
    let version_only = root.len() == 1
        && matches!(root.get("version"), Some(Value::Number(n)) if n.as_i64() == Some(1));
    let change = if root.is_empty() || version_only {
        Change::Delete
    } else {
        Change::Write(to_text(&root, existing.is_none() || ends_nl))
    };
    decision(State::Missing, change, None)
}

#[cfg(test)]
mod tests {
    use super::super::{Change, Operation, State};
    use super::*;

    const CLI: &str = "/opt/docredock/docredock";

    fn written(change: Change) -> String {
        match change {
            Change::Write(text) => text,
            other => panic!("expected a write, got {other:?}"),
        }
    }

    #[test]
    fn mcp_fresh_install_idempotent_and_dry() {
        let fresh = mcp_server(None, CLI, Operation::Status, false);
        assert_eq!((fresh.state, fresh.change), (State::Missing, Change::Keep));
        let install = mcp_server(None, CLI, Operation::Install, false);
        assert_eq!(install.state, State::Installed);
        let once = written(install.change);
        assert!(once.ends_with("}\n"));
        let again = mcp_server(Some(&once), CLI, Operation::Install, false);
        assert_eq!(
            (again.state, again.change),
            (State::Installed, Change::Keep)
        );
        let dry = mcp_server(Some(&once), CLI, Operation::Status, false);
        assert_eq!((dry.state, dry.change), (State::Installed, Change::Keep));
        let gone = mcp_server(Some(&once), CLI, Operation::Uninstall, false);
        assert_eq!((gone.state, gone.change), (State::Missing, Change::Delete));
    }

    #[test]
    fn mcp_refuses_unknown_same_name() {
        let text = r#"{"mcpServers":{"docredock":{"command":"other"}}}"#;
        for op in [Operation::Status, Operation::Install, Operation::Uninstall] {
            let d = mcp_server(Some(text), CLI, op, false);
            assert_eq!((d.state, d.change), (State::Conflict, Change::Keep));
        }
        assert_eq!(
            mcp_server(Some(r#"{"mcpServers":3}"#), CLI, Operation::Status, false).state,
            State::Error
        );
    }

    #[test]
    fn mcp_preserves_unrelated_servers() {
        let text = "{\"mcpServers\":{\"other\":{\"command\":\"x\"}}}\n";
        let install = mcp_server(Some(text), CLI, Operation::Install, true);
        let once = written(install.change);
        assert!(once.contains("\"other\""));
        let back = mcp_server(Some(&once), CLI, Operation::Uninstall, true);
        assert!(written(back.change).contains("\"other\""));
        assert!(
            !written(mcp_server(Some(&once), CLI, Operation::Uninstall, true).change)
                .contains("docredock")
        );
    }

    #[test]
    fn claude_approval_opt_in_and_removal() {
        let install = claude_settings(None, Operation::Install, Some(true));
        assert_eq!(install.1.state, State::Installed);
        let once = written(install.0.change);
        let again = claude_settings(Some(&once), Operation::Install, Some(true));
        assert_eq!(
            (again.0.state, again.0.change, again.1.state, again.1.change),
            (State::Missing, Change::Keep, State::Installed, Change::Keep)
        );
        let omitted = claude_settings(Some(&once), Operation::Install, None);
        assert_eq!(
            (
                omitted.0.state,
                omitted.0.change,
                omitted.1.state,
                omitted.1.change
            ),
            (State::Missing, Change::Keep, State::Installed, Change::Keep)
        );
        let off = claude_settings(Some(&once), Operation::Install, Some(false)).0;
        assert_eq!((off.state, off.change), (State::Missing, Change::Delete));
        let removed = claude_settings(Some(&once), Operation::Uninstall, None).0;
        assert_eq!(
            (removed.state, removed.change),
            (State::Missing, Change::Delete)
        );
        let mixed = r#"{"permissions":{"allow":["Read","mcp__docredock__*"],"deny":["Bash"]},"theme":"dark"}"#;
        let rollback = claude_settings(Some(mixed), Operation::Uninstall, None).0;
        let kept = written(rollback.change);
        assert!(
            kept.contains("\"Read\"") && kept.contains("\"Bash\"") && kept.contains("\"theme\"")
        );
        assert!(!kept.contains("mcp__docredock__*"));
        let dry = claude_settings(Some(&once), Operation::Status, None);
        assert_eq!(
            (dry.0.state, dry.0.change, dry.1.state, dry.1.change),
            (State::Missing, Change::Keep, State::Installed, Change::Keep)
        );
    }

    #[test]
    fn claude_preserves_unrelated_hooks_and_removes_ours() {
        let text = format!("{{\"hooks\":{{\"PreToolUse\":[{{\"matcher\":\"Bash\",\"hooks\":[{{\"type\":\"command\",\"command\":\"user.sh\"}}]}},{{\"matcher\":\"Read\",\"hooks\":[{{\"type\":\"command\",\"command\":\"\\\"{CLI}\\\" hook claude\"}}]}}]}}}}");
        let (hook, approval) = claude_settings(Some(&text), Operation::Install, None);
        assert_eq!((hook.state, hook.detail.as_deref()), (State::Missing, None));
        let merged = written(hook.change);
        assert!(merged.contains("user.sh"));
        assert!(!merged.contains("hook claude"));
        assert_eq!(
            (approval.state, approval.change),
            (State::Missing, Change::Keep)
        );
        assert_eq!(
            claude_settings(Some(&merged), Operation::Install, None)
                .0
                .change,
            Change::Keep
        );
        let dry = claude_settings(Some(&text), Operation::Status, None).0;
        assert_eq!((dry.state, dry.change), (State::Outdated, Change::Keep));
    }

    #[test]
    fn claude_merges_and_fails_closed() {
        let text = format!("{{\"hooks\":{{\"PreToolUse\":[{{\"matcher\":\"Read\",\"hooks\":[{{\"type\":\"command\",\"command\":\"\\\"{CLI}\\\" hook claude\"}}]}}]}}}}");
        let (first, second) = claude_settings(Some(&text), Operation::Install, Some(true));
        let merged = written(first.change);
        assert!(!merged.contains("hook claude"));
        assert!(merged.contains(RULE));
        assert_eq!(second.state, State::Installed);
        let conflict = claude_settings(
            Some(r#"{"permissions":{"deny":["mcp__docredock__x"]}}"#),
            Operation::Install,
            Some(true),
        )
        .1;
        assert_eq!(
            (conflict.state, conflict.change),
            (State::Conflict, Change::Keep)
        );
        assert_eq!(
            claude_settings(Some("{"), Operation::Status, None).0.state,
            State::Error
        );
    }

    #[test]
    fn codex_hooks_lifecycle() {
        let text = format!("{{\"hooks\":{{\"PreToolUse\":[{{\"matcher\":\"^Bash$\",\"hooks\":[{{\"type\":\"command\",\"command\":\"\\\"{CLI}\\\" hook codex\"}}]}},{{\"hooks\":[{{\"command\":\"keep.sh\"}}]}}]}}}}");
        let status = codex_hooks(Some(&text), Operation::Status);
        assert_eq!(
            (status.state, status.change),
            (State::Outdated, Change::Keep)
        );
        let removed = codex_hooks(Some(&text), Operation::Install);
        let kept = written(removed.change);
        assert_eq!(removed.state, State::Missing);
        assert!(kept.contains("keep.sh") && !kept.contains("hook codex"));
        assert_eq!(
            codex_hooks(Some(&kept), Operation::Install).change,
            Change::Keep
        );
        assert_eq!(
            codex_hooks(Some("{\"hooks\":3}"), Operation::Status).state,
            State::Error
        );
    }

    #[test]
    fn copilot_approval_lifecycle() {
        let install = copilot_approval(None, CLI, Operation::Install, Some(true), false);
        let once = written(install.change);
        assert!(once.contains("& \\\"/opt/docredock/docredock\\\" hook copilot-approve"));
        assert!(once.ends_with("}\n"));
        assert_eq!(
            copilot_approval(Some(&once), CLI, Operation::Install, Some(true), false).change,
            Change::Keep
        );
        assert_eq!(
            copilot_approval(Some(&once), CLI, Operation::Install, None, false).change,
            Change::Keep
        );
        let stale = once.replace("timeoutSec\": 10", "timeoutSec\": 99");
        let updated = copilot_approval(Some(&stale), CLI, Operation::Install, None, false);
        assert_eq!(
            (updated.state, written(updated.change) == once),
            (State::Installed, true)
        );
        assert_eq!(
            (copilot_approval(Some(&once), CLI, Operation::Status, None, false).state),
            State::Installed
        );
        assert_eq!(
            copilot_approval(None, CLI, Operation::Install, None, false).change,
            Change::Keep
        );
        let off = copilot_approval(Some(&once), CLI, Operation::Install, Some(false), false);
        assert_eq!((off.state, off.change), (State::Missing, Change::Delete));
        let gone = copilot_approval(Some(&once), CLI, Operation::Uninstall, None, true);
        assert_eq!((gone.state, gone.change), (State::Missing, Change::Delete));
        let win = copilot_approval(
            None,
            "C:\\DocRedock\\DocRedock.exe",
            Operation::Install,
            Some(true),
            true,
        );
        assert!(
            written(win.change).contains("\\\"C:/DocRedock/DocRedock.exe\\\" hook copilot-approve")
        );
    }

    #[test]
    fn copilot_legacy_hook_lifecycle() {
        let text = "{\"version\":1,\"hooks\":{\"preToolUse\":[{\"type\":\"command\",\"bash\":\"\\\"/x/docredock\\\" hook copilot\"},{\"type\":\"command\",\"bash\":\"user.sh\"}]}}";
        let status = copilot_legacy_hook(Some(text), Operation::Status);
        assert_eq!(
            (status.state, status.change),
            (State::Outdated, Change::Keep)
        );
        let removed = copilot_legacy_hook(Some(text), Operation::Install);
        let kept = written(removed.change);
        assert!(kept.contains("user.sh") && !kept.contains("hook copilot"));
        let only_ours = r#"{"version":1,"hooks":{"preToolUse":[{"type":"command","bash":"\"/x/docredock\" hook copilot"}]}}"#;
        let back = copilot_legacy_hook(Some(only_ours), Operation::Uninstall);
        assert_eq!((back.state, back.change), (State::Missing, Change::Delete));
        assert_eq!(
            copilot_legacy_hook(Some(&kept), Operation::Uninstall).change,
            Change::Keep
        );
        assert_eq!(
            copilot_legacy_hook(Some(&kept), Operation::Status).state,
            State::Missing
        );
        assert_eq!(
            copilot_legacy_hook(Some("{\"hooks\":{\"preToolUse\":{}}}"), Operation::Status).state,
            State::Error
        );
    }
}
