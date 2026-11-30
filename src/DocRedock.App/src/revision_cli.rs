use docredock_rust::{restore, Error};
use std::{
    ffi::OsString,
    io::{self, Write},
    path::Path,
};

pub(crate) fn run(
    cmd: &str,
    args: &[OsString],
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<u8> {
    let mut input = None;
    let mut source = None;
    let mut output = None;
    let mut as_json = false;
    let mut positional = false;
    let mut args = args.iter();
    while let Some(argument) = args.next() {
        if !positional && argument == "--" {
            positional = true;
            continue;
        }
        if !positional && super::is_option(argument) {
            if argument == "--json" {
                as_json = true;
                continue;
            }
            let (option, inline) = argument
                .to_str()
                .map(|text| text.split_once('=').unwrap_or((text, "")))
                .unwrap_or_default();
            let target = match (cmd, option) {
                ("rebase", "--source") => &mut source,
                ("rebase", "--output" | "-o") => &mut output,
                _ => return usage(err, cmd),
            };
            let value = if inline.is_empty() {
                let Some(value) = args
                    .next()
                    .filter(|value| !value.is_empty() && !super::is_option(value))
                else {
                    return usage(err, cmd);
                };
                Path::new(value)
            } else {
                Path::new(inline)
            };
            if target.replace(value).is_some() {
                return usage(err, cmd);
            }
        } else if argument.is_empty() || input.replace(Path::new(argument)).is_some() {
            return usage(err, cmd);
        }
    }
    let Some(input) = input else {
        return usage(err, cmd);
    };
    if cmd == "rebase" {
        let Some(source) = source else {
            return usage(err, cmd);
        };
        return match restore::rebase(input, source, output) {
            Ok(result) => {
                if as_json {
                    writeln!(
                        out,
                        "{}",
                        serde_json::json!({
                            "markdown_path":result.output_path.to_string_lossy(),
                            "sidecar_path":result.sidecar_path.to_string_lossy(),
                            "bytes":result.bytes_written,
                        })
                    )?;
                } else {
                    writeln!(out, "Rebased baseline: {}", result.output_path.display())?;
                }
                Ok(0)
            }
            Err(error) => report_error(error, err),
        };
    }
    match restore::diff(input) {
        Ok(report) => {
            if as_json {
                writeln!(out, "{}", report.data)?;
            } else if let Some(operations) = report.data["patch_set"]["operations"].as_array() {
                writeln!(out, "Operations: {}", operations.len())?;
                writeln!(out, "Original mutations: {}", operations.len())?;
                for operation in operations {
                    let kind = operation["kind"].as_str().unwrap_or_default();
                    let id = operation["node_id"].as_str().unwrap_or_default();
                    writeln!(out, "{kind}: {id} (mutates_original=true)")?;
                }
            }
            if !report.valid {
                for diagnostic in report.data["diagnostics"].as_array().into_iter().flatten() {
                    let code = diagnostic["code"].as_str().unwrap_or_default();
                    let message = diagnostic["message"].as_str().unwrap_or_default();
                    writeln!(err, "{code}: {message}")?;
                }
            }
            Ok(if report.valid { 0 } else { 6 })
        }
        Err(error) => report_error(error, err),
    }
}

fn usage(err: &mut impl Write, cmd: &str) -> io::Result<u8> {
    writeln!(
        err,
        "{}",
        if cmd == "diff" {
            "Usage: diff INPUT.md [--json]"
        } else {
            "Usage: rebase INPUT.md --source DOCUMENT [--output NEW.md] [--json]"
        }
    )?;
    Ok(2)
}

fn report_error(error: Error, err: &mut impl Write) -> io::Result<u8> {
    writeln!(err, "{error}")?;
    Ok(error.exit_code())
}
