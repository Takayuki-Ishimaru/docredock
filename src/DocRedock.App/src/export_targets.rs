use std::{
    collections::HashSet,
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

/// Derives an output name from the source and an optional common directory.
pub fn output_path(
    source: &Path,
    directory: Option<&Path>,
    suffix: &str,
    keep_extension: bool,
) -> Result<PathBuf, String> {
    let mut output = if keep_extension {
        source.file_name()
    } else {
        source.file_stem()
    }
    .ok_or("The input document needs a file name.")?
    .to_os_string();
    output.push(suffix);
    Ok(directory
        .or_else(|| source.parent())
        .unwrap_or_else(|| Path::new("."))
        .join(output))
}

/// Rejects planned outputs that alias an input or overlap another output.
pub fn validate(
    inputs: &[PathBuf],
    outputs: impl IntoIterator<Item = PathBuf>,
) -> Result<(), String> {
    let mut source_and_parents = HashSet::new();
    let mut source_handles = HashSet::new();
    for source in inputs {
        let source_path = compare_path(
            source
                .canonicalize()
                .map_err(|error| format!("Cannot resolve '{}': {error}", source.display()))?,
        );
        source_and_parents.extend(source_path.ancestors().map(Path::to_owned));
        source_handles.insert(
            file_id(source)
                .map_err(|error| format!("Cannot identify '{}': {error}", source.display()))?,
        );
    }
    let mut targets = HashSet::new();
    for output in outputs {
        let resolved =
            compare_path(resolve_target(&output).map_err(|error| {
                format!("Cannot resolve output '{}': {error}", output.display())
            })?);
        if source_and_parents.contains(&resolved) {
            return Err(format!(
                "Output overlaps an input document: {}",
                output.display()
            ));
        }
        match fs::symlink_metadata(&output) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    return Err(format!(
                        "Output cannot be a symbolic link: {}",
                        output.display()
                    ));
                }
                if metadata.is_file()
                    && source_handles.contains(&file_id(&output).map_err(|error| {
                        format!("Cannot identify output '{}': {error}", output.display())
                    })?)
                {
                    return Err(format!(
                        "Output path must differ from the input path: {}",
                        output.display()
                    ));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("Cannot inspect '{}': {error}", output.display())),
        }
        if !targets.insert(resolved) {
            return Err(format!(
                "Multiple outputs would use '{}'. Use --keep-source-extension or another output directory.",
                output.display()
            ));
        }
    }
    if targets.iter().any(|target| {
        target
            .ancestors()
            .skip(1)
            .any(|parent| targets.contains(parent))
    }) {
        return Err("Batch output paths overlap.".into());
    }
    Ok(())
}

fn resolve_target(output: &Path) -> io::Result<PathBuf> {
    let full = std::path::absolute(output)?;
    let mut current = full.as_path();
    let mut missing = Vec::<OsString>::new();
    loop {
        match fs::canonicalize(current) {
            Ok(mut found) => {
                found.extend(missing.iter().rev());
                return Ok(found);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let name = current.file_name().ok_or(error)?;
                missing.push(name.to_os_string());
                current = current
                    .parent()
                    .expect("absolute path has a parent before the root");
            }
            Err(error) => return Err(error),
        }
    }
}

fn compare_path(path: PathBuf) -> PathBuf {
    if cfg!(any(target_os = "windows", target_os = "macos")) {
        PathBuf::from(path.to_string_lossy().to_lowercase())
    } else {
        path
    }
}

#[cfg(unix)]
fn file_id(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::metadata(path)?;
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
fn file_id(path: &Path) -> io::Result<(u64, u64)> {
    let file = fs::File::open(path)?;
    let info = winapi_util::file::information(&file)?;
    Ok((info.volume_serial_number(), info.file_index()))
}
