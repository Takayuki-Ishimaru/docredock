use docredock_rust::markdown_render::{self, Format, Options};
use std::{
    ffi::OsString,
    io::{self, Write},
    path::Path,
};

pub(crate) fn run(args: &[OsString], out: &mut impl Write, err: &mut impl Write) -> io::Result<u8> {
    let mut input = None;
    let mut format = None;
    let mut output = None;
    let mut options = Options::default();
    let mut as_json = false;
    let mut overwrite = false;
    let mut positional = false;
    let mut args = args.iter();
    while let Some(argument) = args.next() {
        if !positional && argument == "--" {
            positional = true;
            continue;
        }
        if positional || !super::is_option(argument) {
            if argument.is_empty() || input.replace(Path::new(argument)).is_some() {
                return usage(err);
            }
            continue;
        }
        let Some(text) = argument.to_str() else {
            return usage(err);
        };
        let (key, inline) = text
            .split_once('=')
            .map_or((text, None), |(key, value)| (key, Some(value)));
        match (key, inline) {
            ("--force", None) => {
                overwrite = true;
                continue;
            }
            ("--json", None) => {
                as_json = true;
                continue;
            }
            ("--quiet" | "--verbose", None) => continue,
            _ => {}
        }
        let value = match inline {
            Some(value) if !value.is_empty() => std::ffi::OsStr::new(value),
            Some(_) => return usage(err),
            None => {
                let Some(value) = args
                    .next()
                    .filter(|value| !value.is_empty() && !super::is_option(value))
                else {
                    return usage(err);
                };
                value.as_os_str()
            }
        };
        match key {
            "--format" if format.is_none() => {
                let Some(parsed) = value.to_str().and_then(Format::parse) else {
                    writeln!(
                        err,
                        "Unsupported render format '{}'.",
                        value.to_string_lossy()
                    )?;
                    return Ok(4);
                };
                format = Some(parsed);
            }
            "--output" | "-o" if output.is_none() => output = Some(Path::new(value)),
            "--template" if options.template_path.is_none() => {
                options.template_path = Some(Path::new(value))
            }
            "--font-path" if options.font_path.is_none() => {
                options.font_path = Some(Path::new(value))
            }
            "--mermaid-cli" if options.mermaid_executable.is_none() => {
                options.mermaid_executable = Some(Path::new(value))
            }
            "--title" if options.title.is_none() => {
                let Some(value) = value.to_str() else {
                    return usage(err);
                };
                options.title = Some(value);
            }
            "--font-face-index" if options.font_face_index.is_none() => {
                options.font_face_index = value.to_str().and_then(|text| text.parse::<u32>().ok());
                if options.font_face_index.is_none() {
                    writeln!(err, "--font-face-index must be a non-negative integer.")?;
                    return Ok(2);
                }
            }
            _ => return usage(err),
        }
    }
    let (Some(input), Some(format)) = (input, format) else {
        return usage(err);
    };
    match markdown_render::render_file(input, output, format, overwrite, &options) {
        Ok(result) => {
            let code = u8::from(!result.warnings.is_empty());
            if as_json {
                writeln!(
                    out,
                    "{}",
                    serde_json::json!({
                        "output_path": result.output_path.to_string_lossy(), "bytes_written":result.bytes_written,
                        "fidelity":result.fidelity, "warnings":result.warnings, "exit_code":code,
                        "diagnostics": if format == Format::Pdf {
                            serde_json::json!([{"code": "PdfFontSelected", "severity": "information"}])
                        } else { serde_json::json!([]) },
                    })
                )?;
            } else {
                writeln!(out, "Rendered: {}", result.output_path.display())?;
                writeln!(out, "Fidelity: {}", result.fidelity)?;
                if format == Format::Pdf {
                    writeln!(
                        out,
                        "PdfFontSelected: PDF font resources were selected during rendering."
                    )?;
                }
                for warning in &result.warnings {
                    writeln!(out, "{warning}")?;
                }
            }
            Ok(code)
        }
        Err(error) => {
            writeln!(err, "{error}")?;
            Ok(error.exit_code())
        }
    }
}

fn usage(err: &mut impl Write) -> io::Result<u8> {
    writeln!(
        err,
        "Usage: render INPUT.md --format docx|pptx|xlsx|pdf|html [--output FILE]"
    )?;
    Ok(2)
}
