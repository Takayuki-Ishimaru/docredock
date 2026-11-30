use docredock_rust::agent_integration::{self, Client, Operation, Options};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    path::Path,
};

pub(crate) fn run(args: &[OsString], out: &mut impl Write, err: &mut impl Write) -> io::Result<u8> {
    let mut operation = None;
    let mut clients = Vec::new();
    let mut home = None;
    let mut command = None;
    let mut dry_run = false;
    let mut as_json = false;
    let mut auto_approve = None;
    let mut enforce = None;
    let mut args = args.iter();
    while let Some(argument) = args.next() {
        let Some(text) = argument.to_str() else {
            return usage(err);
        };
        let (option, inline) = text
            .split_once('=')
            .map_or((text, None), |(key, value)| (key, Some(value)));
        let mut value = || {
            inline.or_else(|| {
                args.next()
                    .filter(|value| !super::is_option(value))
                    .and_then(|value| value.to_str())
            })
        };
        match option {
            "install" | "uninstall" | "status" if inline.is_none() && operation.is_none() => {
                operation = Some(match option {
                    "install" => Operation::Install,
                    "uninstall" => Operation::Uninstall,
                    _ => Operation::Status,
                });
            }
            "--client" => {
                let Some(value) = value().filter(|value| !value.trim().is_empty()) else {
                    return usage(err);
                };
                for name in value.split(',').map(str::trim) {
                    match name.to_ascii_lowercase().as_str() {
                        "all" => clients.extend(Client::ALL),
                        "claude" => clients.push(Client::Claude),
                        "copilot" => clients.push(Client::Copilot),
                        "codex" => clients.push(Client::Codex),
                        _ => return usage(err),
                    }
                }
            }
            "--home" | "--command" => {
                let Some(path) = value().filter(|value| !value.is_empty()) else {
                    return usage(err);
                };
                let target = if option == "--home" {
                    &mut home
                } else {
                    &mut command
                };
                if target.replace(Path::new(path)).is_some() {
                    return usage(err);
                }
            }
            "--lang" if value().is_some_and(|value| matches!(value, "en" | "ja")) => {}
            "--dry-run" if inline.is_none() => dry_run = true,
            "--json" if inline.is_none() => as_json = true,
            "--auto-approve" | "--no-auto-approve" if inline.is_none() => {
                let enabled = option == "--auto-approve";
                if auto_approve.is_some_and(|previous| previous != enabled) {
                    return usage(err);
                }
                auto_approve = Some(enabled);
            }
            "--enforce" | "--no-enforce" if inline.is_none() => {
                let enabled = option == "--enforce";
                if enforce.is_some_and(|previous| previous != enabled) {
                    return usage(err);
                }
                enforce = Some(enabled);
            }
            _ => return usage(err),
        }
    }
    let Some(operation) = operation else {
        return usage(err);
    };
    if (auto_approve.is_some() || enforce.is_some()) && operation != Operation::Install
        || dry_run && operation == Operation::Status
    {
        return usage(err);
    }
    let config = Options {
        operation,
        clients: &clients,
        home,
        command,
        dry_run,
        auto_approve,
    };
    let report = match agent_integration::configure(&config) {
        Ok(report) => report,
        Err(error) => {
            writeln!(err, "{error}")?;
            return Ok(error.exit_code());
        }
    };
    if as_json {
        writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&report).map_err(io::Error::other)?
        )?;
    } else {
        let suffix = if dry_run { " (dry run)" } else { "" };
        writeln!(out, "DocRedock agents {}{suffix}", operation.as_str())?;
        for item in report["items"].as_array().into_iter().flatten() {
            let field = |key| item[key].as_str().unwrap_or_default();
            if field("item") == "hook" && field("state") == "missing" && field("action") == "none" {
                continue;
            }
            writeln!(
                out,
                "{:8} {:13} {:10} {:8} {}",
                field("client"),
                field("item"),
                field("state"),
                field("action"),
                field("path")
            )?;
            if let Some(detail) = item["detail"].as_str() {
                writeln!(out, "  {detail}")?;
            }
        }
    }
    Ok(u8::from(report["exit_code"] == 1))
}

fn usage(err: &mut impl Write) -> io::Result<u8> {
    writeln!(err, "Usage: agents install|uninstall|status [--client all|claude|copilot|codex] [--home DIR] [--command PATH] [--json] [--dry-run]")?;
    Ok(2)
}

pub(crate) fn hook(
    args: &[OsString],
    input: impl Read,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<u8> {
    if args.len() != 1 {
        return usage(err);
    }
    let client = args[0].to_str();
    if matches!(client, Some("claude" | "codex")) {
        return Ok(0);
    }
    if client == Some("copilot") {
        writeln!(out, "{{}}")?;
        return Ok(0);
    }
    if client != Some("copilot-approve") {
        return usage(err);
    }
    const MAX_EVENT: u64 = 65_536;
    let mut event = Vec::new();
    let approved = input.take(MAX_EVENT + 1).read_to_end(&mut event).is_ok()
        && event.len() as u64 <= MAX_EVENT
        && agent_integration::approves_copilot_event(&event);
    if approved {
        writeln!(out, "{{\"behavior\":\"allow\"}}")?;
    } else {
        writeln!(out, "{{}}")?;
    }
    Ok(0)
}
