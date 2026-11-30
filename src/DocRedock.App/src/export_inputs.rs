use std::{
    fs,
    path::{Path, PathBuf},
};

const MAX_INPUTS: usize = 10_000;
const MAX_ENTRIES: usize = 100_000;
const MAX_DEPTH: usize = 64;

/// Expands selected files and folders in a stable order without traversing directory links.
pub fn expand(
    inputs: &[PathBuf],
    allow_pdf: bool,
    recursive: bool,
) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    let mut seen = 0;
    for input in inputs {
        collect_input(input, allow_pdf, recursive, &mut seen, &mut files)?;
        check_file_count(&files)?;
    }
    if files.is_empty() {
        return Err("No supported input files found.".into());
    }
    Ok(files)
}

pub enum BatchInput {
    File(PathBuf),
    Failed { path: PathBuf, message: String },
}

/// Discovers a batch without treating one inaccessible input as a failure of its siblings.
pub fn discover_batch(
    inputs: &[PathBuf],
    allow_pdf: bool,
    recursive: bool,
) -> Result<Vec<BatchInput>, String> {
    if inputs.len() > MAX_INPUTS {
        return Err("Too many input documents.".into());
    }
    let mut result = Vec::new();
    let (mut seen, mut count) = (0, 0);
    let mut files = Vec::new();
    for input in inputs {
        let discovery = collect_input(input, allow_pdf, recursive, &mut seen, &mut files);
        if seen > MAX_ENTRIES || count + files.len() > MAX_INPUTS {
            return Err(discovery
                .err()
                .unwrap_or_else(|| "Too many input documents.".into()));
        }
        match discovery {
            Ok(()) if !files.is_empty() => {
                count += files.len();
                result.extend(files.drain(..).map(BatchInput::File));
            }
            result_without_files => {
                let message = result_without_files.err().unwrap_or_else(|| {
                    format!("No supported input files found in '{}'.", input.display())
                });
                result.push(BatchInput::Failed {
                    path: input.clone(),
                    message,
                });
                files.clear();
            }
        }
    }
    Ok(result)
}

fn collect_input(
    input: &Path,
    allow_pdf: bool,
    recursive: bool,
    seen: &mut usize,
    files: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let metadata = fs::metadata(input).map_err(|error| path_error(input, error))?;
    if metadata.is_file() {
        files.push(input.to_owned());
        return Ok(());
    }
    if !metadata.is_dir() {
        return Err(format!(
            "The input must be a regular file or directory: {}",
            input.display()
        ));
    }
    let metadata = fs::symlink_metadata(input).map_err(|error| path_error(input, error))?;
    if is_link(&metadata) {
        return Err(format!(
            "A directory link cannot be traversed: {}",
            input.display()
        ));
    }
    collect(input, allow_pdf, recursive, 0, seen, files)
}

fn collect(
    directory: &Path,
    allow_pdf: bool,
    recursive: bool,
    depth: usize,
    seen: &mut usize,
    files: &mut Vec<PathBuf>,
) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err("Input folders are nested too deeply.".into());
    }
    let mut entries = Vec::new();
    for item in fs::read_dir(directory).map_err(|error| path_error(directory, error))? {
        *seen += 1;
        if *seen > MAX_ENTRIES {
            return Err("Input folders contain too many entries.".into());
        }
        let item = item.map_err(|error| path_error(directory, error))?;
        if !item.file_name().as_encoded_bytes().starts_with(b"~$") {
            entries.push(item.path());
        }
    }
    entries.sort_unstable();
    for path in entries {
        let metadata = fs::symlink_metadata(&path).map_err(|error| path_error(&path, error))?;
        if is_link(&metadata) {
            continue;
        }
        if recursive && metadata.is_dir() {
            collect(&path, allow_pdf, recursive, depth + 1, seen, files)?;
        } else if metadata.is_file() && supported(&path, allow_pdf) {
            files.push(path);
            check_file_count(files)?;
        }
    }
    Ok(())
}

fn check_file_count(files: &[PathBuf]) -> Result<(), String> {
    if files.len() > MAX_INPUTS {
        Err("Too many input documents.".into())
    } else {
        Ok(())
    }
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}

fn supported(path: &Path, allow_pdf: bool) -> bool {
    path.extension().is_some_and(|extension| {
        ["docx", "xlsx", "pptx"]
            .iter()
            .any(|supported| extension.eq_ignore_ascii_case(supported))
            || (allow_pdf && extension.eq_ignore_ascii_case("pdf"))
    })
}

fn path_error(path: &Path, error: std::io::Error) -> String {
    format!("Cannot read '{}': {error}", path.display())
}
