use std::{ffi::OsString, path::PathBuf};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Startup {
    Open(Vec<PathBuf>),
    Version,
    Help,
}

pub(crate) fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Startup, String> {
    let args = args.into_iter().collect::<Vec<_>>();
    match args.as_slice() {
        [version] if version == "--version" || version == "-V" => return Ok(Startup::Version),
        [help] if help == "--help" || help == "-h" => return Ok(Startup::Help),
        _ => (),
    }
    let mut positional_only = false;
    let mut paths = Vec::new();
    for argument in args {
        if !positional_only && argument == "--" {
            positional_only = true;
        } else if !positional_only && argument.as_encoded_bytes().starts_with(b"-") {
            return Err(format!("unknown option '{}'", argument.to_string_lossy()));
        } else if argument.is_empty() {
            return Err("an input path must not be empty".into());
        } else {
            paths.push(PathBuf::from(argument));
        }
    }
    Ok(Startup::Open(paths))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_and_help_are_headless_modes() {
        assert_eq!(parse(["--version".into()]), Ok(Startup::Version));
        assert_eq!(parse(["--help".into()]), Ok(Startup::Help));
        assert!(parse(["--version".into(), "file.docx".into()]).is_err());
    }

    #[test]
    fn startup_paths_can_begin_with_a_dash_after_the_delimiter() {
        assert_eq!(
            parse(["報告書.docx".into(), "--".into(), "-選択.xlsx".into()]),
            Ok(Startup::Open(vec![
                "報告書.docx".into(),
                "-選択.xlsx".into()
            ]))
        );
        assert!(parse(["-選択.xlsx".into()]).is_err());
    }
}
