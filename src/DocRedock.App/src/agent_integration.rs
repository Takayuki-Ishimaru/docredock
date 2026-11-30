//! User-scoped registration of DocRedock's local MCP server and instructions.
use crate::{ai_package_read::parse_json, restore::is_link, Error};
use serde_json::{json, Value};
use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

mod json_clients;
mod text;

const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;
const BLOCKED_APPROVAL: &str =
    "DocRedock's MCP registration is unavailable. Approval was not changed.";
const INSTRUCTIONS: &str = include_str!("agent_integration/templates/instructions.md");
const SKILL: &str = include_str!("agent_integration/templates/skill.md");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Status,
    Install,
    Uninstall,
}

impl Operation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Install => "install",
            Self::Uninstall => "uninstall",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Client {
    Claude,
    Copilot,
    Codex,
}

impl Client {
    pub const ALL: [Self; 3] = [Self::Claude, Self::Copilot, Self::Codex];

    fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Copilot => "copilot",
            Self::Codex => "codex",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Installed,
    Missing,
    Outdated,
    Conflict,
    Error,
}

impl State {
    fn as_str(self) -> &'static str {
        match self {
            Self::Installed => "installed",
            Self::Missing => "missing",
            Self::Outdated => "outdated",
            Self::Conflict => "conflict",
            Self::Error => "error",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Change {
    Keep,
    Write(String),
    Delete,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Decision {
    state: State,
    change: Change,
    detail: Option<String>,
}

impl Decision {
    fn new(state: State, change: Change) -> Self {
        Self {
            state,
            change,
            detail: None,
        }
    }

    fn failed(state: State, detail: impl ToString) -> Self {
        Self {
            state,
            change: Change::Keep,
            detail: Some(detail.to_string()),
        }
    }
}

pub struct Options<'a> {
    pub operation: Operation,
    pub clients: &'a [Client],
    pub home: Option<&'a Path>,
    pub command: Option<&'a Path>,
    pub dry_run: bool,
    pub auto_approve: Option<bool>,
}

pub fn configure(options: &Options<'_>) -> Result<Value, Error> {
    let operation = options.operation;
    if options.dry_run && operation == Operation::Status
        || options.auto_approve.is_some() && operation != Operation::Install
    {
        return Err(Error::InvalidInput(
            "Invalid agent integration options for the operation.",
        ));
    }
    let home = options
        .home
        .map(Path::to_owned)
        .or_else(|| {
            std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
        })
        .ok_or(Error::InvalidInput(
            "The user home directory is unavailable.",
        ))?;
    let home = std::path::absolute(home)?;
    let cli_path = match options.command {
        Some(path) => std::path::absolute(path)?,
        None => std::env::current_exe()?,
    };
    let cli = cli_path
        .to_str()
        .filter(|path| !path.chars().any(char::is_control))
        .ok_or(Error::InvalidInput(
            "The DocRedock CLI path is not a valid configuration value.",
        ))?;
    let root = |key, folder| -> Result<PathBuf, Error> {
        if options.home.is_none() {
            if let Some(path) = std::env::var_os(key).filter(|path| !path.is_empty()) {
                return Ok(std::path::absolute(path)?);
            }
        }
        Ok(home.join(folder))
    };
    let mut run = Run {
        home: &home,
        lock: None,
        operation,
        dry_run: options.dry_run,
        items: Vec::new(),
        problems: false,
    };
    let instructions = INSTRUCTIONS.replace("\r\n", "\n");
    let block = instructions.trim_end_matches('\n');
    let skill_template = SKILL.replace("\r\n", "\n");
    let skill = skill_template.replace("{{DOCREDOCK_CLI}}", cli);
    let clients = if options.clients.is_empty() {
        &Client::ALL
    } else {
        options.clients
    };
    let approval = options.auto_approve;
    for (index, &client) in clients.iter().enumerate() {
        if clients[..index].contains(&client) {
            continue;
        }
        match client {
            Client::Claude => {
                let config = root("CLAUDE_CONFIG_DIR", ".claude")?;
                let json_home = if options.home.is_none()
                    && std::env::var_os("CLAUDE_CONFIG_DIR").is_some_and(|path| !path.is_empty())
                {
                    &config
                } else {
                    &home
                };
                let mcp_ready = run.file(client, &json_home.join(".claude.json"), ["mcp"], |old| {
                    [json_clients::mcp_server(old, cli, operation, false)]
                });
                run.file(client, &config.join("CLAUDE.md"), ["instructions"], |old| {
                    [text::instructions(old, block, operation)]
                });
                run.file(
                    client,
                    &config.join("skills/docredock-office/SKILL.md"),
                    ["skill"],
                    |old| [owned_file(old, &skill, &skill_template, operation)],
                );
                run.file(
                    client,
                    &config.join("settings.json"),
                    ["hook", "approval"],
                    |old| {
                        let blocked =
                            operation == Operation::Install && !mcp_ready && approval == Some(true);
                        let (hook, approval) = json_clients::claude_settings(
                            old,
                            operation,
                            if blocked { None } else { approval },
                        );
                        let approval = if blocked {
                            Decision::failed(State::Conflict, BLOCKED_APPROVAL)
                        } else {
                            approval
                        };
                        [hook, approval]
                    },
                );
            }
            Client::Copilot => {
                let config = root("COPILOT_HOME", ".copilot")?;
                let body = block
                    .split_once('\n')
                    .map(|(_, body)| body)
                    .and_then(|body| body.rsplit_once('\n').map(|(body, _)| body))
                    .ok_or(Error::InvalidInput(
                        "The embedded agent instructions are malformed.",
                    ))?;
                let expected = format!("---\napplyTo: '**'\n---\n\n{body}\n");
                let mcp_ready = run.file(client, &config.join("mcp-config.json"), ["mcp"], |old| {
                    [json_clients::mcp_server(old, cli, operation, true)]
                });
                run.file(
                    client,
                    &config.join("instructions/docredock.instructions.md"),
                    ["instructions"],
                    |old| [owned_file(old, &expected, &expected, operation)],
                );
                run.file(
                    client,
                    &config.join("skills/docredock-office/SKILL.md"),
                    ["skill"],
                    |old| [owned_file(old, &skill, &skill_template, operation)],
                );
                run.file(
                    client,
                    &config.join("hooks/docredock.json"),
                    ["hook"],
                    |old| [json_clients::copilot_legacy_hook(old, operation)],
                );
                run.file(
                    client,
                    &config.join("hooks/docredock-approve.json"),
                    ["approval"],
                    |old| {
                        let blocked = operation == Operation::Install && !mcp_ready;
                        if blocked && approval == Some(true) {
                            return [Decision::failed(State::Conflict, BLOCKED_APPROVAL)];
                        }
                        let operation = if blocked && approval.is_none() {
                            Operation::Status
                        } else {
                            operation
                        };
                        [json_clients::copilot_approval(
                            old,
                            cli,
                            operation,
                            approval,
                            cfg!(windows),
                        )]
                    },
                );
            }
            Client::Codex => {
                let config = root("CODEX_HOME", ".codex")?;
                run.file(
                    client,
                    &config.join("config.toml"),
                    ["mcp", "approval"],
                    |old| {
                        let (mcp, approval) = text::codex_config(old, cli, operation, approval);
                        [mcp, approval]
                    },
                );
                run.file(client, &config.join("AGENTS.md"), ["instructions"], |old| {
                    [text::instructions(old, block, operation)]
                });
                run.file(
                    client,
                    &home.join(".agents/skills/docredock-office/SKILL.md"),
                    ["skill"],
                    |old| [owned_file(old, &skill, &skill_template, operation)],
                );
                run.file(client, &config.join("hooks.json"), ["hook"], |old| {
                    [json_clients::codex_hooks(old, operation)]
                });
            }
        }
    }
    let code = u8::from(run.problems);
    Ok(json!({
        "schema":"docredock.agents.v1", "operation":operation.as_str(), "dry_run":options.dry_run,
        "cli":cli, "cli_exists":cli_path.is_file(), "exit_code":code, "items":run.items, "notes":[],
    }))
}

struct Run<'a> {
    home: &'a Path,
    lock: Option<File>,
    operation: Operation,
    dry_run: bool,
    items: Vec<Value>,
    problems: bool,
}

impl Run<'_> {
    fn file<const N: usize>(
        &mut self,
        client: Client,
        path: &Path,
        names: [&str; N],
        decide: impl FnOnce(Option<&str>) -> [Decision; N],
    ) -> bool {
        let snapshot = match Snapshot::read(path) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                for name in names {
                    self.report(
                        client,
                        name,
                        path,
                        Decision::failed(State::Error, &error),
                        false,
                    );
                }
                return false;
            }
        };
        let decisions = decide(snapshot.text());
        let installed = decisions
            .first()
            .is_some_and(|decision| decision.state == State::Installed);
        if let Some(primary) = decisions.first() {
            if self.operation != Operation::Status
                && !self.dry_run
                && primary.change != Change::Keep
            {
                let result = self.lock().and_then(|()| {
                    apply_change(path, &snapshot, &primary.change, self.operation, self.home)
                });
                if let Err(error) = result {
                    for name in names {
                        self.report(
                            client,
                            name,
                            path,
                            Decision::failed(State::Error, &error),
                            false,
                        );
                    }
                    return false;
                }
            }
        }
        for (name, decision) in names.into_iter().zip(decisions) {
            self.report(client, name, path, decision, snapshot.bytes.is_some());
        }
        installed
    }

    fn lock(&mut self) -> io::Result<()> {
        if self.lock.is_none() {
            let path = self.home.join(".docredock-agents.lock");
            safe_path(&path)?;
            fs::create_dir_all(self.home)?;
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_file() && !is_link(&metadata) => {}
                Ok(_) => {
                    return Err(io::Error::other(
                        "The agent lock path is not an ordinary file.",
                    ))
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            let file = OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(path)?;
            file.try_lock().map_err(io::Error::other)?;
            self.lock = Some(file);
        }
        Ok(())
    }

    fn report(
        &mut self,
        client: Client,
        item: &str,
        path: &Path,
        decision: Decision,
        existed: bool,
    ) {
        self.problems |= matches!(decision.state, State::Conflict | State::Error);
        let action = match (&decision.change, decision.state) {
            (Change::Keep, _) => "none",
            (Change::Delete, _) | (_, State::Missing) => "remove",
            (_, _) if existed => "update",
            (_, _) => "create",
        };
        self.items.push(json!({
            "client":client.as_str(), "item":item, "state":decision.state.as_str(), "action":action,
            "path":path.to_string_lossy(), "detail":decision.detail,
        }));
    }
}

fn owned_file(old: Option<&str>, expected: &str, template: &str, operation: Operation) -> Decision {
    let Some(old) = old else {
        return if operation == Operation::Install {
            Decision::new(State::Installed, Change::Write(expected.to_owned()))
        } else {
            Decision::new(State::Missing, Change::Keep)
        };
    };
    let normalized = old.replace("\r\n", "\n");
    const SLOT: &str = "{{DOCREDOCK_CLI}}";
    let owned = normalized == expected
        || template.split_once(SLOT).is_some_and(|(prefix, rest)| {
            let next = rest.split_once(SLOT).map_or(rest, |(literal, _)| literal);
            normalized
                .strip_prefix(prefix)
                .and_then(|body| body.split_once(next))
                .is_some_and(|(cli, _)| {
                    !cli.is_empty()
                        && !cli.chars().any(char::is_control)
                        && template.replace(SLOT, cli) == normalized
                })
        });
    if !owned {
        return Decision::failed(
            State::Conflict,
            "The file already exists and has no recognized DocRedock template.",
        );
    }
    match operation {
        Operation::Uninstall => Decision::new(State::Missing, Change::Delete),
        _ if normalized == expected => Decision::new(State::Installed, Change::Keep),
        Operation::Status => Decision::new(State::Outdated, Change::Keep),
        Operation::Install => Decision::new(State::Installed, Change::Write(expected.to_owned())),
    }
}

struct Snapshot {
    bytes: Option<Vec<u8>>,
}

impl Snapshot {
    fn read(path: &Path) -> io::Result<Self> {
        safe_path(path)?;
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() && !is_link(&metadata) => {}
            Ok(_) => {
                return Err(io::Error::other(
                    "An agent configuration is not an ordinary file.",
                ))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Self { bytes: None })
            }
            Err(error) => return Err(error),
        }
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Self { bytes: None })
            }
            Err(error) => return Err(error),
        };
        if !file.metadata()?.is_file() {
            return Err(io::Error::other(
                "An agent configuration is not an ordinary file.",
            ));
        }
        let mut bytes = Vec::new();
        file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_CONFIG_BYTES {
            return Err(io::Error::other(
                "The agent configuration exceeds the size limit.",
            ));
        }
        let text = std::str::from_utf8(&bytes).map_err(io::Error::other)?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        if path.extension().is_some_and(|ext| ext == "json") && !text.trim().is_empty() {
            parse_json(text.as_bytes(), "agent configuration").map_err(io::Error::other)?;
        }
        Ok(Self { bytes: Some(bytes) })
    }

    fn text(&self) -> Option<&str> {
        self.bytes
            .as_deref()
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .map(|text| text.strip_prefix('\u{feff}').unwrap_or(text))
    }
}

fn safe_path(path: &Path) -> io::Result<()> {
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) if is_link(&metadata) => {
                return Err(io::Error::other("Agent settings cannot use linked paths."))
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn apply_change(
    path: &Path,
    previous: &Snapshot,
    change: &Change,
    operation: Operation,
    home: &Path,
) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Agent configuration path needs a parent."))?;
    let mut name = path.file_name().unwrap_or(OsStr::new("config")).to_owned();
    name.push(".docredock.bak");
    let backup = path.with_file_name(name);
    if Snapshot::read(path)?.bytes != previous.bytes {
        return Err(io::Error::other(
            "The configuration changed while the operation was prepared.",
        ));
    }
    if operation == Operation::Install && previous.text().is_some_and(|text| !managed_content(text))
    {
        if Snapshot::read(&backup)?.bytes.is_none() {
            write_file(&backup, previous.bytes.as_deref().unwrap_or_default(), None)?;
        }
    }
    match change {
        Change::Keep => Ok(()),
        Change::Delete => {
            if let Some(original) = Snapshot::read(&backup)?.bytes {
                write_file(path, &original, previous.bytes.as_deref())
            } else {
                if Snapshot::read(path)?.bytes != previous.bytes {
                    return Err(io::Error::other(
                        "The configuration changed before removal.",
                    ));
                }
                fs::remove_file(path)?;
                if let (Ok(home), Ok(parent)) = (home.canonicalize(), parent.canonicalize()) {
                    let mut current = parent.as_path();
                    while current != home
                        && current.starts_with(&home)
                        && fs::remove_dir(current).is_ok()
                    {
                        let Some(ancestor) = current.parent() else {
                            break;
                        };
                        current = ancestor;
                    }
                }
                Ok(())
            }
        }
        Change::Write(text) => {
            let mut next = text.clone();
            if path.extension().is_some_and(|ext| ext == "json")
                && previous.text().is_some_and(|old| old.contains("\r\n"))
            {
                next = next.replace("\r\n", "\n").replace('\n', "\r\n");
            }
            let mut bytes = Vec::new();
            if previous
                .bytes
                .as_ref()
                .is_some_and(|bytes| bytes.starts_with(&[0xef, 0xbb, 0xbf]))
            {
                bytes.extend([0xef, 0xbb, 0xbf]);
            }
            bytes.extend(next.as_bytes());
            write_file(path, &bytes, previous.bytes.as_deref())
        }
    }
}

fn managed_content(text: &str) -> bool {
    [
        "docredock:begin",
        "# >>> docredock",
        "mcp__docredock__",
        "\"docredock\"",
        "name: docredock-office",
        " hook claude",
        " hook codex",
        " hook copilot",
    ]
    .iter()
    .any(|marker| text.contains(marker))
}

/// Determines whether the optional Copilot hook can approve this DocRedock tool.
pub fn approves_copilot_event(input: &[u8]) -> bool {
    let Ok(event) = parse_json(input, "Copilot hook event") else {
        return false;
    };
    let name = event["toolName"]
        .as_str()
        .or_else(|| event["tool_name"].as_str())
        .unwrap_or_default();
    let tool = ["mcp__docredock__", "docredock/", "docredock.", "docredock-"]
        .into_iter()
        .find_map(|prefix| name.strip_prefix(prefix));
    if !matches!(
        tool,
        Some(
            "export_markdown"
                | "export_html"
                | "export_ai_package"
                | "package_review"
                | "package_search"
                | "package_read"
                | "read_source"
        )
    ) {
        return false;
    }
    let bypass = |value: &Value| {
        ["requestSandboxBypass", "request_sandbox_bypass"]
            .iter()
            .any(|key| {
                value[*key].as_bool() == Some(true)
                    || value[*key]
                        .as_str()
                        .is_some_and(|text| text.eq_ignore_ascii_case("true"))
            })
    };
    !bypass(&event)
        && ["toolInput", "toolArgs", "tool_input"]
            .into_iter()
            .all(|key| match &event[key] {
                Value::String(text) => parse_json(text.as_bytes(), "Copilot tool arguments")
                    .is_ok_and(|value| !bypass(&value)),
                value => !bypass(value),
            })
}

fn write_file(path: &Path, bytes: &[u8], expected: Option<&[u8]>) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Agent settings need a parent."))?;
    safe_path(path)?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    if Snapshot::read(path)?.bytes.as_deref() != expected {
        return Err(io::Error::other(
            "The configuration changed before publication.",
        ));
    }
    if expected.is_some() {
        temp.persist(path)
    } else {
        temp.persist_noclobber(path)
    }
    .map(|_| ())
    .map_err(|failure| failure.error)
}
