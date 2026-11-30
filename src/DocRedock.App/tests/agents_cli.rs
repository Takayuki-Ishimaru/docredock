use serde_json::Value;
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
};

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_docredock-rust"))
}

fn disposable_directory() -> tempfile::TempDir {
    let parent = std::env::temp_dir();
    // macOS exposes its real temporary directory through /var; use its physical path
    // so this test also exercises the production refusal of linked settings paths.
    #[cfg(target_os = "macos")]
    let parent = fs::canonicalize(parent).unwrap();
    tempfile::tempdir_in(parent).unwrap()
}

fn agents(home: &Path, args: &[&str]) -> Output {
    cli()
        .arg("agents")
        .args(args)
        .arg("--json")
        .arg("--home")
        .arg(home)
        .output()
        .unwrap()
}

fn report(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| panic!("{error}: {output:?}"))
}

#[test]
fn installs_updates_and_uninstalls_all_three_clients_in_a_disposable_home() {
    let temporary = disposable_directory();
    let home = temporary.path().join("home");
    let planned = agents(&home, &["install", "--dry-run"]);
    assert!(planned.status.success(), "{planned:?}");
    assert_eq!(report(&planned)["schema"], "docredock.agents.v1");
    assert_eq!(report(&planned)["items"].as_array().unwrap().len(), 15);
    assert!(!home.exists());

    let codex = home.join(".codex");
    fs::create_dir_all(&codex).unwrap();
    let config = codex.join("config.toml");
    let personal = b"\xef\xbb\xbffavorite = 'keep'\r\n";
    fs::write(&config, personal).unwrap();
    let installed = agents(&home, &["install"]);
    assert!(installed.status.success(), "{installed:?}");
    let first = fs::read(&config).unwrap();
    assert!(first.starts_with(personal));
    assert!(String::from_utf8_lossy(&first).contains("[mcp_servers.docredock]"));
    assert_eq!(
        fs::read(codex.join("config.toml.docredock.bak")).unwrap(),
        personal
    );
    assert!(home.join(".claude.json").is_file());
    assert!(home.join(".copilot/mcp-config.json").is_file());
    assert!(home
        .join(".agents/skills/docredock-office/SKILL.md")
        .is_file());
    let repeated = agents(&home, &["install"]);
    assert!(repeated.status.success(), "{repeated:?}");
    assert!(report(&repeated)["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|item| item["action"] == "none"));
    assert_eq!(fs::read(&config).unwrap(), first);
    assert!(!String::from_utf8_lossy(&first).contains("approval_mode"));

    let relocated = home.join("tool copy").join("DocRedock.Cli");
    let relocated = relocated.to_str().unwrap();
    let update = agents(
        &home,
        &["install", "--client", "codex", "--command", relocated],
    );
    assert!(update.status.success(), "{update:?}");
    assert!(report(&update)["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| { item["item"] == "skill" && item["action"] == "update" }));
    let installed_skill =
        fs::read_to_string(home.join(".agents/skills/docredock-office/SKILL.md")).unwrap();
    assert_eq!(installed_skill.matches(relocated).count(), 2);
    let moved_status = agents(
        &home,
        &["status", "--client", "codex", "--command", relocated],
    );
    assert!(moved_status.status.success(), "{moved_status:?}");
    assert!(report(&moved_status)["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| { item["item"] == "skill" && item["state"] == "installed" }));

    let approve = agents(&home, &["install", "--client", "codex", "--auto-approve"]);
    assert!(approve.status.success(), "{approve:?}");
    assert!(fs::read_to_string(&config)
        .unwrap()
        .contains("default_tools_approval_mode"));
    let status = agents(&home, &["status", "--client", "codex"]);
    assert!(report(&status)["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| {
            item["item"] == "approval" && item["state"] == "installed" && item["action"] == "none"
        }));
    let revoke = agents(
        &home,
        &["install", "--client", "codex", "--no-auto-approve"],
    );
    assert!(revoke.status.success(), "{revoke:?}");
    assert!(!fs::read_to_string(&config)
        .unwrap()
        .contains("approval_mode"));

    let removed = agents(&home, &["uninstall"]);
    assert!(removed.status.success(), "{removed:?}");
    assert_eq!(fs::read(&config).unwrap(), personal);
    assert!(!home.join(".claude.json").exists());
    assert!(!home.join(".copilot/mcp-config.json").exists());
    assert!(!home
        .join(".agents/skills/docredock-office/SKILL.md")
        .exists());
}

#[test]
fn ambiguous_or_unmanaged_config_is_preserved() {
    let temp = disposable_directory();
    let copilot = temp.path().join(".copilot");
    let claude = temp.path().join(".claude");
    fs::create_dir(&copilot).unwrap();
    fs::create_dir(&claude).unwrap();
    let copilot_config = copilot.join("mcp-config.json");
    let claude_config = claude.join("settings.json");
    let hooks = copilot.join("hooks");
    fs::create_dir(&hooks).unwrap();
    let approval = hooks.join("docredock-approve.json");
    let unmanaged =
        r#"{"mcpServers":{"docredock":{"command":"my-custom-program","args":["other-command"]}}}"#;
    let duplicate = r#"{"permissions":{"allow":["read"]},"permissions":{"allow":[]}}"#;
    fs::write(&copilot_config, unmanaged).unwrap();
    fs::write(&claude_config, duplicate).unwrap();
    let custom_hook = r#"{"version":1,"hooks":{"permissionRequest":[{"type":"command","bash":"my-private-approval"}]}}"#;
    fs::write(&approval, custom_hook).unwrap();
    let result = agents(temp.path(), &["install", "--auto-approve"]);
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert_eq!(fs::read_to_string(copilot_config).unwrap(), unmanaged);
    assert_eq!(fs::read_to_string(claude_config).unwrap(), duplicate);
    assert_eq!(fs::read_to_string(approval).unwrap(), custom_hook);
}

#[test]
fn approval_hook_only_accepts_known_document_tools_and_rejects_bypass_requests() {
    let run = |event: &str| {
        let mut child = cli()
            .args(["hook", "copilot-approve"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(event.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        report(&output)
    };
    assert_eq!(
        run(r#"{"toolName":"mcp__docredock__read_source"}"#)["behavior"],
        "allow"
    );
    for refused in [
        r#"{"toolName":"unrelated-docredock-other"}"#,
        r#"{"toolName":"docredock/run_shell"}"#,
        r#"{"toolName":"docredock/read_source","toolInput":"{\"requestSandboxBypass\":true}"}"#,
        r#"{"toolName":"docredock/read_source","requestSandboxBypass":true,"requestSandboxBypass":false}"#,
    ] {
        assert_eq!(run(refused), serde_json::json!({}));
    }
}

#[test]
fn marker_examples_survive_and_unrelated_windows_project_keys_are_allowed() {
    let temp = disposable_directory();
    let codex = temp.path().join(".codex");
    fs::create_dir(&codex).unwrap();
    let config = codex.join("config.toml");
    let guide = codex.join("AGENTS.md");
    let example = "prompt = '''\n# >>> docredock >>>\nexample\n# <<< docredock <<<\n'''\n";
    let fenced = "```md\n<!-- docredock:begin -->\nexample\n<!-- docredock:end -->\n```\n";
    fs::write(&config, example).unwrap();
    fs::write(&guide, fenced).unwrap();
    let result = agents(temp.path(), &["install", "--client", "codex"]);
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert_eq!(fs::read_to_string(&config).unwrap(), example);
    assert_eq!(fs::read_to_string(&guide).unwrap(), fenced);

    let unrelated = "[projects.'C:\\Users\\Example']\r\ntrust_level = \"trusted\"\n";
    fs::write(&config, unrelated).unwrap();
    fs::write(&guide, "# My guide\n").unwrap();
    let result = agents(temp.path(), &["install", "--client", "codex"]);
    assert!(result.status.success(), "{result:?}");
    let contents = fs::read_to_string(&config).unwrap();
    assert!(contents.starts_with(unrelated));
    assert!(contents.contains("[mcp_servers.docredock]"));
}

#[test]
fn setup_does_not_approve_a_different_server_using_the_same_name() {
    let temp = disposable_directory();
    let home = temp.path();
    let claude = home.join(".claude.json");
    let copilot = home.join(".copilot/mcp-config.json");
    fs::create_dir(copilot.parent().unwrap()).unwrap();
    let different = r#"{"mcpServers":{"docredock":{"command":"different-tool","args":["mcp"]}}}"#;
    fs::write(&claude, different).unwrap();
    fs::write(&copilot, different).unwrap();
    let result = agents(
        home,
        &["install", "--client", "claude,copilot", "--auto-approve"],
    );
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    let result = report(&result);
    assert_eq!(
        result["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| { item["item"] == "approval" && item["state"] == "conflict" })
            .count(),
        2
    );
    assert!(!home.join(".claude/settings.json").exists());
    assert!(!home.join(".copilot/hooks/docredock-approve.json").exists());
    assert_eq!(fs::read_to_string(claude).unwrap(), different);
    assert_eq!(fs::read_to_string(copilot).unwrap(), different);
}

#[test]
fn migrates_null_permissions_and_leaves_unrelated_or_mixed_hook_entries() {
    let temp = disposable_directory();
    let home = temp.path();
    let claude = home.join(".claude/settings.json");
    let copilot = home.join(".copilot/hooks/docredock.json");
    for path in [&claude, &copilot] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
    }
    let settings = serde_json::json!({
        "permissions": {"allow": null},
        "hooks": {"PreToolUse":[
            {"matcher":"Empty personal group","hooks":[]},
            {"matcher":"Old DocRedock","hooks":[{"type":"command","command":"\"/x/docredock\" hook claude"}]}
        ]},
    });
    fs::write(&claude, settings.to_string()).unwrap();
    let mixed = serde_json::json!({
        "version":1, "hooks":{"preToolUse":[{
            "type":"command",
            "bash":"\"/x/docredock\" hook copilot",
            "powershell":"& 'C:/company/check.ps1'"
        }]},
    })
    .to_string();
    fs::write(&copilot, &mixed).unwrap();
    let result = agents(
        home,
        &["install", "--client", "claude,copilot", "--auto-approve"],
    );
    assert!(result.status.success(), "{result:?}");
    let settings: Value = serde_json::from_slice(&fs::read(claude).unwrap()).unwrap();
    assert_eq!(
        settings["permissions"]["allow"],
        serde_json::json!(["mcp__docredock__*"])
    );
    assert_eq!(
        settings["hooks"]["PreToolUse"],
        serde_json::json!([
            {"matcher":"Empty personal group","hooks":[]}
        ])
    );
    assert_eq!(fs::read_to_string(copilot).unwrap(), mixed);
}
