use super::{
    canonical_future_path, check_destination, checked_file_name, compare_hash, hash_reader,
    invalid, load_workspace_header, open_projection, path_eq, projection_sidecar,
    projection_sidecar_path, read_front_matter, text, verify_workspace, verify_workspace_header,
    Projection, Sidecar, Storage, Workspace, CHECKSUMS, MANIFEST, MAX_MEMBERS, MAX_WORKSPACE_BYTES,
};
use crate::{
    roundtrip_export::{transaction::replace_sidecar, SidecarForm},
    Error,
};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

/// Integrity and capability information from a verified round-trip workspace.
#[derive(Debug)]
pub struct Verification {
    pub document_id: String,
    pub format: String,
    pub projection_changed: bool,
    pub byte_restore: bool,
    pub editable_restore: bool,
    pub macro_enabled: bool,
    pub ocr_completed: u64,
    pub ocr_unavailable: u64,
    pub ocr_failed: u64,
    pub member_count: usize,
}

/// Paths written during a portable bundle or sidecar conversion.
#[derive(Debug)]
pub struct Transported {
    pub output_path: PathBuf,
    pub markdown_path: Option<PathBuf>,
    pub sidecar_path: Option<PathBuf>,
    pub entry_count: usize,
}

/// Checks a Markdown projection, its directory or ZIP sidecar, or a portable bundle.
/// The report distinguishes changed Markdown from sidecar integrity failures.
pub fn verify(input: &Path) -> Result<Verification, Error> {
    if is_markdown(input) && !input.is_dir() {
        let projection = open_bound_projection(input)?;
        let sidecar = Sidecar::open(projection_sidecar(&projection)?)?;
        return report(verify_workspace(sidecar, &projection, None)?);
    }
    let sidecar = Sidecar::open(input.to_owned())?;
    if sidecar.files.contains_key(MANIFEST) {
        return report(verify_sibling(sidecar)?.1);
    }
    let scratch = tempfile::tempdir()?;
    let (_, _, workspace) = extract_bundle(sidecar, scratch.path())?;
    report(workspace)
}

/// Writes a compatible .drmdpkg bundle containing the projection and its sidecar.
/// When sidecar_only is true, converts a directory sidecar to a separate ZIP file.
pub fn pack(
    markdown: &Path,
    output: Option<&Path>,
    sidecar_only: bool,
    overwrite: bool,
) -> Result<Transported, Error> {
    let projection = open_bound_projection(markdown)?;
    let sidecar = Sidecar::open(projection_sidecar(&projection)?)?;
    if sidecar_only && !matches!(sidecar.storage, Storage::Folder) {
        return Err(Error::InvalidInput(
            "Packing a sidecar requires a directory sidecar.",
        ));
    }
    let mut workspace = verify_workspace(sidecar, &projection, None)?;
    let markdown_name = basename(&projection.path)?.to_owned();
    let sidecar_name = basename(&workspace.sidecar.path)?.to_owned();
    let prefix = if sidecar_only {
        String::new()
    } else {
        // A moved bundle should still resolve the binding from the same Markdown.
        if !is_markdown(&projection.path)
            || !has_extension(&workspace.sidecar.path, "drmd")
            || workspace.sidecar.path.parent() != projection.path.parent()
        {
            return Err(Error::InvalidInput(
                "Portable bundles require a Markdown file and its sibling .drmd sidecar.",
            ));
        }
        format!("{sidecar_name}/")
    };
    let output = match output {
        Some(path) => std::path::absolute(path)?,
        None if !sidecar_only => projection.path.with_extension("drmdpkg"),
        None => {
            return Err(Error::InvalidInput(
                "Packing a sidecar requires an output path.",
            ))
        }
    };
    let historical = workspace.manifest["source"]["original_path"]
        .as_str()
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| {
            projection.path.with_file_name(
                workspace.manifest["source"]["file_name"]
                    .as_str()
                    .unwrap_or_default(),
            )
        });
    let protected = [
        projection.path.to_owned(),
        workspace.sidecar.path.to_owned(),
        historical,
    ];
    check_destination(&output, &workspace.sidecar.path, &protected, overwrite)?;
    let entry_count = workspace.sidecar.files.len() + usize::from(!sidecar_only);
    let expanded = workspace.sidecar.files.values().copied().sum::<u64>()
        + if sidecar_only {
            0
        } else {
            projection.bytes.len() as u64
        };
    if entry_count > MAX_MEMBERS || expanded > MAX_WORKSPACE_BYTES {
        return Err(invalid(
            "The portable package exceeds its size or entry count limit.",
        ));
    }
    let parent = parent(&output)?;
    fs::create_dir_all(parent)?;
    let mut staging = tempfile::NamedTempFile::new_in(parent)?;
    let markdown_entry =
        (!sidecar_only).then_some((markdown_name.as_str(), projection.bytes.as_slice()));
    write_package(
        staging.as_file_mut(),
        &mut workspace,
        markdown_entry,
        &prefix,
    )?;
    check_destination(&output, &workspace.sidecar.path, &protected, overwrite)?;
    if overwrite {
        staging.persist(&output).map_err(|error| error.error)?;
    } else {
        staging
            .persist_noclobber(&output)
            .map_err(|error| error.error)?;
    }
    Ok(Transported {
        output_path: output,
        markdown_path: None,
        sidecar_path: None,
        entry_count,
    })
}

/// Replaces a verified directory sidecar with a ZIP sidecar at the same path.
pub fn pack_sidecar_in_place(markdown: &Path) -> Result<Transported, Error> {
    let projection = open_bound_projection(markdown)?;
    let output = canonical_future_path(&projection_sidecar_path(&projection, true)?)?;
    let entry_count = replace_sidecar(&output, SidecarForm::Directory, |next| {
        let sidecar = Sidecar::open(output.clone())?;
        if !matches!(sidecar.storage, Storage::Folder) {
            return Err(Error::InvalidInput(
                "Packing a sidecar requires a directory sidecar.",
            ));
        }
        let mut workspace = verify_workspace(sidecar, &projection, None)?;
        let mut file = File::create_new(next)?;
        write_package(&mut file, &mut workspace, None, "")?;
        drop(file);
        let verified = verify_workspace(Sidecar::open(next.to_owned())?, &projection, None)?;
        Ok(verified.sidecar.files.len())
    })?;
    Ok(Transported {
        output_path: output,
        markdown_path: None,
        sidecar_path: None,
        entry_count,
    })
}

fn write_package(
    file: &mut File,
    workspace: &mut Workspace,
    markdown: Option<(&str, &[u8])>,
    prefix: &str,
) -> Result<(), Error> {
    let mut zip = ZipWriter::new(file);
    let entry = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    if let Some((name, bytes)) = markdown {
        zip.start_file(name, entry).map_err(zip_error)?;
        zip.write_all(bytes)?;
    }
    for name in member_names(&workspace.sidecar) {
        zip.start_file(format!("{prefix}{name}"), entry)
            .map_err(zip_error)?;
        copy_verified_member(workspace, &name, &mut zip)?;
    }
    let file = zip.finish().map_err(zip_error)?;
    file.sync_all()?;
    if file.metadata()?.len() > MAX_WORKSPACE_BYTES {
        return Err(invalid(
            "The portable package exceeds its stored file size limit.",
        ));
    }
    Ok(())
}

/// Verifies a ZIP sidecar or a portable bundle before atomically publishing a
/// new directory. Existing destination directories are refused.
pub fn unpack(input: &Path, output: Option<&Path>) -> Result<Transported, Error> {
    let archive = Sidecar::open(input.to_owned())?;
    if !matches!(archive.storage, Storage::Zip(_)) {
        return Err(Error::InvalidInput(
            "Unpack requires a ZIP sidecar or portable bundle.",
        ));
    }
    let standalone = archive.files.contains_key(MANIFEST);
    let output = match output {
        Some(path) => std::path::absolute(path)?,
        None if !standalone => archive.path.with_extension(""),
        None => {
            return Err(Error::InvalidInput(
                "Unpacking a sidecar requires an output directory.",
            ))
        }
    };
    let resolved = canonical_future_path(&output)?;
    if path_eq(&resolved, &archive.path) {
        return Err(Error::InvalidInput("Unpack output overlaps its input."));
    }
    match fs::symlink_metadata(&output) {
        Ok(_) => return Err(Error::Exists(output)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let entry_count = archive.files.len();
    let parent = parent(&output)?;
    fs::create_dir_all(parent)?;
    let staging = tempfile::tempdir_in(parent)?;
    let (markdown_name, sidecar_name) = if standalone {
        let (_, mut workspace) = verify_sibling(archive)?;
        write_sidecar_members(staging.path(), &mut workspace)?;
        (None, None)
    } else {
        let (markdown, sidecar, verified) = extract_bundle(archive, staging.path())?;
        drop(verified);
        (Some(markdown), Some(sidecar))
    };
    move_new_directory(staging.path(), &output).map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            Error::Exists(output.clone())
        } else {
            Error::Io(error)
        }
    })?;
    Ok(Transported {
        markdown_path: markdown_name.map(|name| output.join(name)),
        sidecar_path: sidecar_name.map(|name| output.join(name)),
        output_path: output,
        entry_count,
    })
}

/// Replaces a verified ZIP sidecar with a directory sidecar at the same path.
pub fn unpack_sidecar_in_place(input: &Path) -> Result<Transported, Error> {
    if !has_extension(input, "drmd") {
        return Err(Error::InvalidInput(
            "In-place unpack requires a .drmd sidecar.",
        ));
    }
    let output = canonical_future_path(&std::path::absolute(input)?)?;
    let entry_count = replace_sidecar(&output, SidecarForm::Zip, |next| {
        let archive = Sidecar::open(output.clone())?;
        if !matches!(archive.storage, Storage::Zip(_)) || !archive.files.contains_key(MANIFEST) {
            return Err(Error::InvalidInput(
                "In-place unpack requires a ZIP sidecar.",
            ));
        }
        let (projection, mut workspace) = verify_sibling(archive)?;
        fs::create_dir(next)?;
        write_sidecar_members(next, &mut workspace)?;
        let verified = verify_workspace(Sidecar::open(next.to_owned())?, &projection, None)?;
        Ok(verified.sidecar.files.len())
    })?;
    Ok(Transported {
        output_path: output,
        markdown_path: None,
        sidecar_path: None,
        entry_count,
    })
}

fn write_sidecar_members(root: &Path, workspace: &mut Workspace) -> Result<(), Error> {
    for name in member_names(&workspace.sidecar) {
        let mut file = create_member(root, &name)?;
        copy_verified_member(workspace, &name, &mut file)?;
        file.sync_all()?;
    }
    Ok(())
}

fn report(workspace: Workspace) -> Result<Verification, Error> {
    let manifest = &workspace.manifest;
    let capabilities = &manifest["capabilities"];
    let source = &manifest["source"];
    let ocr = &manifest["ocr"]["status_summary"];
    Ok(Verification {
        document_id: text(manifest, "document_id")?.to_owned(),
        format: text(source, "format")?.to_owned(),
        projection_changed: workspace.projection_changed,
        byte_restore: capabilities["byte_restore"].as_bool().unwrap_or(false)
            && manifest["preservation"]["f0_byte_restore"] != false,
        editable_restore: capabilities["editable_restore"].as_bool().unwrap_or(false),
        macro_enabled: source["macro_enabled"].as_bool().unwrap_or(false),
        ocr_completed: ocr["completed"].as_u64().unwrap_or(0),
        ocr_unavailable: ocr["unavailable"].as_u64().unwrap_or(0),
        ocr_failed: ocr["failed"].as_u64().unwrap_or(0),
        member_count: workspace.sidecar.files.len(),
    })
}

fn verify_sibling(mut sidecar: Sidecar) -> Result<(Projection, Workspace), Error> {
    let header = load_workspace_header(&mut sidecar)?;
    let name = text(&header.manifest["projection"], "file_name")?;
    checked_file_name(name)?;
    let projection = open_bound_projection(&sidecar.path.with_file_name(name))?;
    let workspace = verify_workspace_header(sidecar, &projection, None, header)?;
    Ok((projection, workspace))
}

fn extract_bundle(
    mut bundle: Sidecar,
    scratch: &Path,
) -> Result<(String, String, Workspace), Error> {
    if !matches!(bundle.storage, Storage::Zip(_)) {
        return Err(Error::InvalidInput("A portable bundle must be a ZIP file."));
    }
    let mut markdown_name = None;
    let mut sidecar_name = None;
    for name in bundle.files.keys() {
        if let Some((root, _)) = name.split_once('/') {
            if !has_extension(Path::new(root), "drmd")
                || sidecar_name.is_some_and(|previous| previous != root)
            {
                return Err(invalid(
                    "The bundle must have exactly one top-level sidecar.",
                ));
            }
            sidecar_name = Some(root);
        } else if !is_markdown(Path::new(name)) || markdown_name.replace(name.as_str()).is_some() {
            return Err(invalid(
                "The bundle must have exactly one top-level Markdown file.",
            ));
        }
    }
    let markdown_name = markdown_name
        .ok_or_else(|| invalid("The bundle has no Markdown file."))?
        .to_owned();
    let sidecar_name = sidecar_name
        .ok_or_else(|| invalid("The bundle has no sidecar."))?
        .to_owned();
    for name in member_names(&bundle) {
        let size = bundle.files[&name];
        let mut file = create_member(scratch, &name)?;
        hash_reader(bundle.open_member(&name)?, size, &mut file)?;
        file.sync_all()?;
    }
    let projection = open_bound_projection(&scratch.join(&markdown_name))?;
    let sidecar = Sidecar::open(scratch.join(&sidecar_name))?;
    if !path_eq(
        &fs::canonicalize(projection_sidecar(&projection)?)?,
        &sidecar.path,
    ) {
        return Err(invalid(
            "The Markdown binding does not match the bundled sidecar.",
        ));
    }
    let workspace = verify_workspace(sidecar, &projection, None)?;
    Ok((markdown_name, sidecar_name, workspace))
}

fn member_names(sidecar: &Sidecar) -> Vec<String> {
    sidecar.files.keys().cloned().collect()
}

pub(super) fn open_bound_projection(path: &Path) -> Result<Projection, Error> {
    let projection = open_projection(path)?;
    if read_front_matter(&projection.bytes)?.get("drmd_schema") != Some(&"1.0") {
        return Err(Error::InvalidInput(
            "A DocRedock Markdown projection is required.",
        ));
    }
    Ok(projection)
}

fn copy_verified_member(
    workspace: &mut Workspace,
    name: &str,
    writer: &mut impl Write,
) -> Result<(), Error> {
    if name == CHECKSUMS {
        writer.write_all(&workspace.checksum_bytes)?;
    } else {
        let size = workspace.sidecar.files[name];
        let (digest, _) = hash_reader(workspace.sidecar.open_member(name)?, size, writer)?;
        compare_hash(&digest, &workspace.checksums[name], name)?;
    }
    Ok(())
}

fn create_member(root: &Path, name: &str) -> Result<File, Error> {
    let path = root.join(name);
    fs::create_dir_all(parent(&path)?)?;
    Ok(File::create_new(path)?)
}

fn parent(path: &Path) -> Result<&Path, Error> {
    path.parent()
        .ok_or(Error::InvalidInput("The output needs a parent directory."))
}

fn basename(path: &Path) -> Result<&str, Error> {
    let name = path
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or(Error::InvalidInput(
            "A portable path needs a UTF-8 file name.",
        ))?;
    checked_file_name(name)?;
    Ok(name)
}

fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension()
        .is_some_and(|value| value.eq_ignore_ascii_case(extension))
}

fn is_markdown(path: &Path) -> bool {
    has_extension(path, "md")
}

fn zip_error(error: zip::result::ZipError) -> Error {
    invalid(error.to_string())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn move_new_directory(source: &Path, output: &Path) -> io::Result<()> {
    use std::{
        ffi::CString,
        os::{
            raw::{c_char, c_int, c_uint},
            unix::ffi::OsStrExt,
        },
    };
    #[cfg(target_os = "linux")]
    extern "C" {
        fn renameat2(
            from_fd: c_int,
            from: *const c_char,
            to_fd: c_int,
            to: *const c_char,
            flags: c_uint,
        ) -> c_int;
    }
    #[cfg(target_os = "macos")]
    extern "C" {
        fn renamex_np(from: *const c_char, to: *const c_char, flags: c_uint) -> c_int;
    }
    let from = CString::new(source.as_os_str().as_bytes()).map_err(io::Error::other)?;
    let to = CString::new(output.as_os_str().as_bytes()).map_err(io::Error::other)?;
    // Each pointer addresses a live C string. The exclusive flags also reject empty destinations.
    #[cfg(target_os = "linux")]
    let code = unsafe { renameat2(-100, from.as_ptr(), -100, to.as_ptr(), 1) };
    #[cfg(target_os = "macos")]
    let code = unsafe { renamex_np(from.as_ptr(), to.as_ptr(), 4) };
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
pub(crate) fn move_new_directory(source: &Path, output: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
    }
    let wide = |path: &Path| {
        let mut value: Vec<u16> = path.as_os_str().encode_wide().collect();
        if value.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Path contains a NUL.",
            ));
        }
        value.push(0);
        Ok(value)
    };
    let from = wide(source)?;
    let to = wide(output)?;
    // Both paths are NUL-terminated in live buffers and flags=0 requires an absent destination.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub(crate) fn move_new_directory(_source: &Path, _output: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Exclusive directory publication is unsupported on this operating system.",
    ))
}
