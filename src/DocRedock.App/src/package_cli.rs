use docredock_rust::ai_package_read;
use serde_json::Value;
use std::{
    ffi::OsString,
    fmt::Write as _,
    io::{self, Write},
    path::Path,
};

pub fn run(args: &[OsString], out: &mut impl Write, err: &mut impl Write) -> io::Result<u8> {
    let (action, mut response, json, fail_on_review) = match package(args) {
        Ok(result) => result,
        Err(message) => {
            writeln!(err, "{}", terminal_text(&message))?;
            return Ok(2);
        }
    };
    if response["status"] == "review-required" {
        let reasons = response["stop_reasons"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(
            err,
            "Review required ({reasons}). Run package review and use --allow-review after confirmation."
        )?;
        return Ok(11);
    }
    let needs_review = response["review_required"] == true;
    if action == "review" && json {
        response["affected_parts"] = if needs_review {
            response["parts"].clone()
        } else {
            serde_json::json!([])
        };
        response["affected_parts_scope"] =
            serde_json::json!(if needs_review { "package" } else { "none" });
    }
    if json {
        writeln!(out, "{response}")?;
    } else {
        match action {
            "review" => out.write_all(
                response["review_markdown"]
                    .as_str()
                    .unwrap_or_default()
                    .as_bytes(),
            )?,
            "read" => {
                out.write_all(response["markdown"].as_str().unwrap_or_default().as_bytes())?
            }
            "search" => write_matches(&response, out)?,
            _ => unreachable!(),
        }
    }
    if action == "search" && response["match_count"] == 0 {
        writeln!(err, "No matching part.")?;
    }
    Ok(if fail_on_review && needs_review {
        11
    } else {
        0
    })
}

fn package(args: &[OsString]) -> Result<(&str, Value, bool, bool), String> {
    let [action, path, args @ ..] = args else {
        return Err("package requires review, read or search followed by a package path.".into());
    };
    let path = Path::new(path);
    let action = action.to_str().unwrap_or("");
    let (mut part, mut query, mut detail) = (None, None, None);
    let mut allow_review = false;
    let mut require_hidden_review = false;
    let mut fail_on_review = false;
    let mut json = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match (action, arg.to_str()) {
            (_, Some("--json")) => json = true,
            (_, Some("--require-hidden-review")) => require_hidden_review = true,
            ("review", Some("--fail-on-review")) => fail_on_review = true,
            ("read" | "search", Some("--allow-review")) => allow_review = true,
            ("read", Some("--part")) if part.is_none() => {
                part = Some(text_option(args.next(), "--part")?);
            }
            ("read", Some(value)) if part.is_none() && !value.starts_with('-') => {
                part = Some(value)
            }
            ("read", Some("--with-sources")) if detail.is_none() => detail = Some("groups"),
            ("read", Some("--source-detail")) if detail.is_none() => {
                detail = match text_option(args.next(), "--source-detail")? {
                    value @ ("full" | "compact") => Some(value),
                    _ => return Err("--source-detail requires full or compact.".into()),
                };
            }
            ("search", Some("--query")) if query.is_none() => {
                query = Some(text_option(args.next(), "--query")?);
            }
            ("search", Some(value)) if query.is_none() && !value.starts_with('-') => {
                query = Some(value)
            }
            _ => return Err(format!("Invalid package option: {}", arg.to_string_lossy())),
        }
    }
    if detail.is_some() && !json {
        return Err("--with-sources and --source-detail require --json.".into());
    }
    let result = match action {
        "review" => ai_package_read::review_with_hidden_review(path, require_hidden_review),
        "read" => ai_package_read::read_with_hidden_review(
            path,
            part.ok_or("package read requires --part.")?,
            allow_review,
            detail,
            require_hidden_review,
        ),
        "search" => ai_package_read::search_with_hidden_review(
            path,
            query.ok_or("package search requires a query.")?,
            allow_review,
            require_hidden_review,
        ),
        _ => return Err("Unknown package action. Use review, read or search.".into()),
    };
    result
        .map(|response| (action, response, json, fail_on_review))
        .map_err(|error| error.to_string())
}

fn write_matches(response: &Value, out: &mut impl Write) -> io::Result<()> {
    for matched in response["matches"].as_array().into_iter().flatten() {
        let locations = matched["locations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|location| location["label"].as_str())
            .map(terminal_text)
            .collect::<Vec<_>>()
            .join("; ");
        let id = terminal_text(matched["part_id"].as_str().unwrap_or_default());
        writeln!(out, "{id} — {locations}")?;
        for line in matched["lines"].as_array().into_iter().flatten() {
            let text = terminal_text(line["text"].as_str().unwrap_or_default());
            write!(out, "  {}: {text}", line["number"])?;
            if let Some(heading) = line["heading"].as_str() {
                write!(out, "  [{}]", terminal_text(heading))?;
            }
            writeln!(out)?;
        }
    }
    Ok(())
}

fn terminal_text(value: &str) -> String {
    let mut safe = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\u{0000}'..='\u{001f}' | '\u{007f}'..='\u{009f}' => {
                let _ = write!(safe, "\\x{:02x}", u32::from(ch));
            }
            '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}' => {
                let _ = write!(safe, "\\u{:04x}", u32::from(ch));
            }
            _ => safe.push(ch),
        }
    }
    safe
}

fn text_option<'a>(value: Option<&'a OsString>, name: &str) -> Result<&'a str, String> {
    value
        .and_then(|value| value.to_str())
        .filter(|value| !value.trim().is_empty() && !value.starts_with("--"))
        .ok_or_else(|| format!("{name} requires a value."))
}
