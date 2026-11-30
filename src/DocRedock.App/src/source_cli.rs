use docredock_rust::source::{self, Selector};
use std::{
    ffi::OsString,
    io::{self, Write},
    path::{Path, PathBuf},
};

pub(crate) fn run(args: &[OsString], out: &mut impl Write, err: &mut impl Write) -> io::Result<u8> {
    let mut args = args.iter();
    let Some(path) = args
        .next()
        .filter(|path| !path.is_empty() && !super::is_option(path))
    else {
        writeln!(err, "source requires an input document.")?;
        return Ok(2);
    };
    let path = PathBuf::from(path);
    let read = || {
        let (mut select, mut range, mut language) = (None, None, None);
        let mut output = None;
        let mut overwrite = false;
        let (mut offset, mut max_chars, mut allow_pdf, mut ocr) = (0, 16_000, false, false);
        let mut args = args;
        while let Some(option) = args.next() {
            let name = option.to_str().ok_or("Invalid source option.")?;
            if matches!(name, "--allow-pdf" | "--json" | "--ocr" | "--force") {
                allow_pdf |= name == "--allow-pdf";
                ocr |= name == "--ocr";
                overwrite |= name == "--force";
                continue;
            }
            if matches!(name, "--output" | "-o") {
                let path = args
                    .next()
                    .filter(|path| {
                        !path.is_empty() && !super::is_option(path) && path.as_os_str() != "-"
                    })
                    .ok_or("--output requires a file path.")?;
                if output.replace(Path::new(path)).is_some() {
                    return Err("Specify --output only once.".into());
                }
                continue;
            }
            let value = args
                .next()
                .filter(|value| !value.is_empty() && !super::is_option(value))
                .and_then(|value| value.to_str())
                .ok_or_else(|| format!("Option '{name}' requires a value."))?;
            let index = |value: &str| {
                value
                    .parse::<usize>()
                    .map_err(|_| format!("Invalid value for '{name}'."))
            };
            let next = match name {
                "--part" => Some(Selector::Part(value)),
                "--image" => Some(Selector::Image(value, None)),
                "--node" => Some(Selector::Node(value)),
                "--sheet" => Some(Selector::Sheet(value, None)),
                "--slide" => Some(Selector::Slide(index(value)?)),
                "--page" => Some(Selector::Page(index(value)?)),
                "--range" => {
                    range = Some(value);
                    None
                }
                "--offset" => {
                    offset = index(value)?;
                    None
                }
                "--max-chars" => {
                    max_chars = index(value)?;
                    None
                }
                "--ocr-lang" | "--ocr-language" => {
                    language = Some(value);
                    None
                }
                _ => return Err(format!("Unknown source option: {name}")),
            };
            if let Some(next) = next {
                if select.replace(next).is_some() {
                    return Err("Specify at most one source selector.".into());
                }
            }
        }
        let mut select = select.unwrap_or(Selector::Inventory);
        if let Some(range) = range {
            let Selector::Sheet(sheet, _) = select else {
                return Err("--range requires --sheet.".into());
            };
            select = Selector::Sheet(sheet, Some(range));
        }
        if ocr || language.is_some() {
            let Selector::Image(image, _) = select else {
                return Err("Source OCR requires --image.".into());
            };
            select = Selector::Image(image, Some(language.unwrap_or("eng")));
        }
        Ok((
            select,
            allow_pdf,
            offset,
            max_chars,
            output.map(|path| (path, overwrite)),
        ))
    };
    let (selector, allow_pdf, offset, max_chars, output) = match read() {
        Ok(args) => args,
        Err(message) => {
            writeln!(err, "{message}")?;
            return Ok(2);
        }
    };
    let result =
        source::read_with_saved_image(&path, selector, allow_pdf, offset, max_chars, output);
    match result {
        Ok(result) => {
            writeln!(out, "{}", result.data)?;
            Ok(0)
        }
        Err(error) => {
            writeln!(err, "{error}")?;
            Ok(error.exit_code())
        }
    }
}
