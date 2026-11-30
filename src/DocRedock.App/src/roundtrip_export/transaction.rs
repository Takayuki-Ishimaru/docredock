use std::{
    fs::{self, File, Metadata, OpenOptions, TryLockError},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};

use crate::{
    restore::{checked_file_name, hex_digest, is_link, move_new_directory},
    Error,
};

use super::{digest, invalid, write_synced, SidecarForm};

const MAX_EXISTING_SIDECAR: u64 = 1024 * 1024 * 1024;
const JOURNAL: &str = "transaction";
const SIDECAR_FORM: &str = "docredock-sidecar-form-v1";

/// Stage both outputs on the target volume, then exchange them with rollback
/// so a refused Markdown write cannot leave a new companion workspace behind.
pub(super) fn publish<'a>(
    source: &Path,
    projection: &Path,
    sidecar: &Path,
    markdown: &[u8],
    parts: impl Iterator<Item = (&'a str, &'a [u8])>,
    form: SidecarForm,
    overwrite: bool,
) -> Result<(), Error> {
    crate::cancellation::checkpoint()?;
    let directory = projection
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(directory)?;
    let sidecar_name = name(sidecar)?;
    let projection_name = name(projection)?;
    let (active, lock_path) = sidecar_paths(directory, sidecar_name);
    let _lock = acquire(&lock_path)?;
    recover(&active, projection, sidecar)?;
    let old_projection = existing(projection, source, false, overwrite)?;
    let old_sidecar = existing(sidecar, source, true, overwrite)?;
    let staging = tempfile::Builder::new()
        .prefix(".docredock-stage-")
        .tempdir_in(directory)?;
    let next_sidecar = staging.path().join("next.drmd");
    let next_projection = staging.path().join("next.md");
    write_synced(&next_projection, markdown)?;
    match form {
        SidecarForm::Directory => {
            fs::create_dir(&next_sidecar)?;
            for (name, bytes) in parts {
                crate::cancellation::checkpoint()?;
                let member = next_sidecar.join(name);
                if let Some(parent) = member.parent() {
                    fs::create_dir_all(parent)?;
                }
                write_synced(&member, bytes)?;
            }
        }
        SidecarForm::Zip => {
            let mut zip = zip::ZipWriter::new(File::create_new(&next_sidecar)?);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            for (name, bytes) in parts {
                crate::cancellation::checkpoint()?;
                zip.start_file(name, options).map_err(invalid)?;
                zip.write_all(bytes)?;
            }
            zip.finish().map_err(invalid)?.sync_all()?;
        }
    }
    let previous = Previous {
        projection: old_projection,
        sidecar: old_sidecar,
    };
    let fingerprints = Fingerprints {
        projection: fingerprint(&next_projection)?,
        sidecar: fingerprint(&next_sidecar)?,
    };
    let journal = journal(projection_name, sidecar_name, previous, &fingerprints);
    write_synced(&staging.path().join(JOURNAL), journal.as_bytes())?;
    crate::cancellation::checkpoint()?;
    move_new_directory(staging.path(), &active)?;
    let exchange = slots(&active, projection, sidecar, previous);
    let outcome = exchange
        .iter()
        .try_for_each(Slot::install)
        .and_then(|_| retire(&active).map_err(Error::from));
    if let Err(error) = outcome {
        if let Err(rollback) = recover(&active, projection, sidecar) {
            return Err(io::Error::other(format!(
                "Could not publish round-trip outputs: {error}. Rollback failed: {rollback}. The recovery workspace remains at '{}'.",
                active.display(),
            )).into());
        }
        return Err(error);
    }
    Ok(())
}

/// Change the storage form under the same lock used by round-trip export.
pub(crate) fn replace_sidecar(
    sidecar: &Path,
    previous_form: SidecarForm,
    build: impl FnOnce(&Path) -> Result<usize, Error>,
) -> Result<usize, Error> {
    let sidecar_name = name(sidecar)?;
    let directory = sidecar.parent().ok_or(Error::InvalidInput(
        "The sidecar path has no parent directory.",
    ))?;
    let (active, lock_path) = sidecar_paths(directory, sidecar_name);
    if metadata(&active)?.is_none() {
        require_sidecar_form(sidecar, previous_form)?;
    }
    let _lock = acquire(&lock_path)?;
    let projection = sidecar.with_extension("md");
    recover(&active, &projection, sidecar)?;
    require_sidecar_form(sidecar, previous_form)?;
    let old_hash = fingerprint(sidecar)?;
    let staging = tempfile::Builder::new()
        .prefix(".docredock-stage-")
        .tempdir_in(directory)?;
    let next = staging.path().join("next.drmd");
    let entries = build(&next)?;
    let new_hash = fingerprint(&next)?;
    check_sidecar_hash(sidecar, &old_hash)?;
    write_synced(
        &staging.path().join(JOURNAL),
        format!("{SIDECAR_FORM}\n{sidecar_name}\n{old_hash}\n{new_hash}\n").as_bytes(),
    )?;
    move_new_directory(staging.path(), &active)?;
    let backup = active.join("previous.drmd");
    let next = active.join("next.drmd");
    let exchange = (|| {
        move_new_directory(sidecar, &backup)?;
        check_sidecar_hash(&backup, &old_hash)?;
        move_new_directory(&next, sidecar)?;
        check_sidecar_hash(sidecar, &new_hash)?;
        retire(&active)
    })();
    if let Err(error) = exchange {
        if let Err(rollback) = recover(&active, &projection, sidecar) {
            return Err(io::Error::other(format!(
                "Could not change the sidecar form: {error}. Rollback failed: {rollback}. The recovery workspace remains at '{}'.",
                active.display(),
            )).into());
        }
        return Err(error.into());
    }
    Ok(entries)
}

fn require_sidecar_form(sidecar: &Path, form: SidecarForm) -> Result<(), Error> {
    let valid = metadata(sidecar)?.is_some_and(|metadata| {
        !is_link(&metadata)
            && match form {
                SidecarForm::Directory => metadata.is_dir(),
                SidecarForm::Zip => metadata.is_file(),
            }
    });
    if !valid {
        return Err(Error::InvalidInput(match form {
            SidecarForm::Directory => "In-place pack requires a directory sidecar.",
            SidecarForm::Zip => "In-place unpack requires a ZIP sidecar.",
        }));
    }
    Ok(())
}

fn sidecar_paths(directory: &Path, sidecar_name: &str) -> (PathBuf, PathBuf) {
    let name = if cfg!(any(windows, target_os = "macos")) {
        sidecar_name.to_lowercase()
    } else {
        sidecar_name.to_owned()
    };
    let lock_id = digest(name.as_bytes());
    (
        directory.join(format!(".docredock-stage-{}", &lock_id[..24])),
        directory.join(format!(".docredock-{}.lock", &lock_id[..24])),
    )
}

fn check_sidecar_hash(path: &Path, expected: &str) -> io::Result<()> {
    if fingerprint(path)? != expected {
        return Err(recovery_conflict(path));
    }
    Ok(())
}

fn acquire(path: &Path) -> Result<File, Error> {
    if let Some(metadata) = metadata(path)? {
        if !metadata.is_file() || is_link(&metadata) {
            return Err(Error::InvalidInput(
                "A round-trip lock path is not a regular file.",
            ));
        }
    }
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(TryLockError::WouldBlock) => Err(Error::Exists(path.to_owned())),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

fn name(path: &Path) -> Result<&str, Error> {
    path.file_name()
        .and_then(|name| name.to_str())
        .ok_or(Error::InvalidInput(
            "Round-trip outputs need UTF-8 file names.",
        ))
}

#[derive(Clone, Copy)]
struct Previous {
    projection: bool,
    sidecar: bool,
}

struct Fingerprints {
    projection: String,
    sidecar: String,
}

fn journal(
    projection: &str,
    sidecar: &str,
    previous: Previous,
    fingerprints: &Fingerprints,
) -> String {
    format!(
        "docredock-roundtrip-v2\n{projection}\n{sidecar}\n{}\n{}\n{}\n{}\n",
        previous.projection, previous.sidecar, fingerprints.projection, fingerprints.sidecar,
    )
}

fn recover(active: &Path, projection: &Path, sidecar: &Path) -> Result<(), Error> {
    let Some(stage) = metadata(active)? else {
        return Ok(());
    };
    if !stage.is_dir() || is_link(&stage) {
        return Err(Error::InvalidInput(
            "The round-trip recovery path is not a workspace.",
        ));
    }
    let marker = active.join(JOURNAL);
    if !metadata(&marker)?.is_some_and(|meta| meta.is_file() && !is_link(&meta)) {
        return Err(Error::InvalidInput(
            "The round-trip recovery workspace has no valid journal.",
        ));
    }
    let mut data = String::new();
    File::open(&marker)?
        .take(16_385)
        .read_to_string(&mut data)?;
    let mut lines = data.lines();
    let names_equal = |value: &str, expected: &str| {
        if cfg!(any(windows, target_os = "macos")) {
            value.to_lowercase() == expected.to_lowercase()
        } else {
            value == expected
        }
    };
    let invalid_names =
        || Error::InvalidInput("The recovery workspace names do not match the output pair.");
    if data.len() > 16_384 || !data.ends_with('\n') {
        return Err(invalid_names());
    }
    match lines.next() {
        Some(SIDECAR_FORM) => return recover_sidecar(active, sidecar, lines, names_equal),
        Some("docredock-roundtrip-v2") => {}
        _ => return Err(invalid_names()),
    }
    let projection_name = lines.next().ok_or_else(invalid_names)?;
    let sidecar_name = lines.next().ok_or_else(invalid_names)?;
    checked_file_name(projection_name)?;
    checked_file_name(sidecar_name)?;
    let original_projection = projection.with_file_name(projection_name);
    let original_sidecar = sidecar.with_file_name(sidecar_name);
    if !original_projection
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        || !names_equal(
            name(&original_projection.with_extension("drmd"))?,
            sidecar_name,
        )
        || !names_equal(sidecar_name, name(sidecar)?)
    {
        return Err(Error::InvalidInput(
            "The recovery workspace names do not match the output pair.",
        ));
    }
    let mut flag = || {
        lines
            .next()
            .and_then(|line| line.parse::<bool>().ok())
            .ok_or(Error::InvalidInput(
                "The recovery workspace journal is incomplete.",
            ))
    };
    let previous = Previous {
        projection: flag()?,
        sidecar: flag()?,
    };
    let projection_hash = journal_fingerprint(&mut lines)?;
    let sidecar_hash = journal_fingerprint(&mut lines)?;
    if lines.next().is_some() {
        return Err(Error::InvalidInput(
            "The recovery workspace journal is malformed.",
        ));
    }
    let old = slots(active, &original_projection, &original_sidecar, previous);
    // Check both slots before moving either one. A post-crash manual edit
    // must stay where the user left it, and both backups must stay recoverable.
    let plans = [
        old[0].plan_rollback(sidecar_hash)?,
        old[1].plan_rollback(projection_hash)?,
    ];
    for (slot, plan) in old.iter().zip(plans).rev() {
        slot.rollback(plan)?;
    }
    retire(active)?;
    Ok(())
}

fn journal_fingerprint<'a>(lines: &mut std::str::Lines<'a>) -> Result<&'a str, Error> {
    lines
        .next()
        .filter(|value| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or(Error::InvalidInput(
            "The recovery workspace fingerprints are missing.",
        ))
}

fn recover_sidecar(
    active: &Path,
    sidecar: &Path,
    mut lines: std::str::Lines<'_>,
    names_equal: impl Fn(&str, &str) -> bool,
) -> Result<(), Error> {
    let sidecar_name = name(sidecar)?;
    if !lines
        .next()
        .is_some_and(|value| names_equal(value, sidecar_name))
    {
        return Err(recovery_conflict(sidecar).into());
    }
    let old_hash = journal_fingerprint(&mut lines)?;
    let new_hash = journal_fingerprint(&mut lines)?;
    if lines.next().is_some() {
        return Err(recovery_conflict(sidecar).into());
    }
    for entry in fs::read_dir(active)? {
        let entry_name = entry?.file_name();
        if !matches!(
            entry_name.to_str(),
            Some(JOURNAL | "previous.drmd" | "next.drmd")
        ) {
            return Err(recovery_conflict(sidecar).into());
        }
    }
    let backup = active.join("previous.drmd");
    let next = active.join("next.drmd");
    let layout = (
        unlinked_exists(&backup)?,
        unlinked_exists(&next)?,
        unlinked_exists(sidecar)?,
    );
    // Validate every copy before moving any path. Moving the installed copy
    // back to staging makes rollback itself restartable.
    match layout {
        (false, true, true) => {
            check_sidecar_hash(sidecar, old_hash)?;
            check_sidecar_hash(&next, new_hash)?;
        }
        (true, true, false) => {
            check_sidecar_hash(&backup, old_hash)?;
            check_sidecar_hash(&next, new_hash)?;
            move_new_directory(&backup, sidecar)?;
        }
        (true, false, true) => {
            check_sidecar_hash(&backup, old_hash)?;
            check_sidecar_hash(sidecar, new_hash)?;
            move_new_directory(sidecar, &next)?;
            check_sidecar_hash(&next, new_hash)?;
            move_new_directory(&backup, sidecar)?;
        }
        _ => return Err(recovery_conflict(sidecar).into()),
    }
    retire(active)?;
    Ok(())
}

fn slots<'a>(
    active: &Path,
    projection: &'a Path,
    sidecar: &'a Path,
    previous: Previous,
) -> [Slot<'a>; 2] {
    [
        Slot::new(
            sidecar,
            active.join("next.drmd"),
            active.join("previous.drmd"),
            previous.sidecar,
        ),
        Slot::new(
            projection,
            active.join("next.md"),
            active.join("previous.md"),
            previous.projection,
        ),
    ]
}

fn retire(active: &Path) -> Result<(), io::Error> {
    // The atomic move marks publication or rollback complete. Cleanup may be
    // interrupted without exposing a partially removed journal on the next run.
    let directory = active
        .parent()
        .ok_or_else(|| io::Error::other("A recovery workspace has no parent."))?;
    let retired = tempfile::Builder::new()
        .prefix(".docredock-retired-")
        .tempdir_in(directory)?;
    move_new_directory(active, &retired.path().join("workspace"))
}

fn existing(path: &Path, source: &Path, sidecar: bool, overwrite: bool) -> Result<bool, Error> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    if !overwrite {
        return Err(Error::Exists(path.to_owned()));
    }
    if is_link(&metadata) || (!sidecar && !metadata.is_file()) {
        return Err(Error::InvalidInput(
            "An output cannot replace a linked path or an unrelated directory.",
        ));
    }
    if metadata.is_file() && same_file::is_same_file(source, path)?
        || metadata.is_dir() && source.starts_with(path.canonicalize()?)
    {
        return Err(Error::InvalidInput(
            "An output would replace the input document.",
        ));
    }
    if sidecar && !known_sidecar(path, &metadata) {
        return Err(Error::InvalidInput(
            "An existing sidecar path is not a DocRedock workspace.",
        ));
    }
    Ok(true)
}

fn known_sidecar(path: &Path, metadata: &Metadata) -> bool {
    let manifest = if metadata.is_dir() {
        let manifest = path.join("manifest.json");
        if !fs::symlink_metadata(&manifest).is_ok_and(|data| data.is_file() && !is_link(&data)) {
            return false;
        }
        File::open(&manifest).ok().and_then(read_manifest)
    } else if metadata.is_file() && metadata.len() <= MAX_EXISTING_SIDECAR {
        (|| {
            let mut file = File::open(path).ok()?;
            let count = zip::unstable::read::ZipIterable::try_new(&mut file, Default::default())
                .ok()?
                .len();
            if count > 50_000 {
                return None;
            }
            let mut archive = zip::ZipArchive::new(file).ok()?;
            let entry = archive.by_name("manifest.json").ok()?;
            read_manifest(entry)
        })()
    } else {
        None
    };
    manifest.is_some_and(|value| {
        value["schema_version"] == "1.1"
            && value["document_id"].is_string()
            && value["source"]["sha256"].is_string()
    })
}

fn read_manifest(reader: impl Read) -> Option<serde_json::Value> {
    const MAX: u64 = 1024 * 1024;
    let mut bytes = Vec::new();
    reader.take(MAX + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

struct Slot<'a> {
    path: &'a Path,
    next: PathBuf,
    backup: PathBuf,
    previous: bool,
}

struct Rollback {
    remove_installed: bool,
    restore_backup: bool,
}

impl<'a> Slot<'a> {
    fn new(path: &'a Path, next: PathBuf, backup: PathBuf, previous: bool) -> Self {
        Self {
            path,
            next,
            backup,
            previous,
        }
    }

    fn install(&self) -> Result<(), Error> {
        if self.previous {
            move_new_directory(self.path, &self.backup)?;
        }
        move_new_directory(&self.next, self.path)?;
        Ok(())
    }

    fn plan_rollback(&self, installed_hash: &str) -> Result<Rollback, io::Error> {
        let backup = unlinked_exists(&self.backup)?;
        let next = unlinked_exists(&self.next)?;
        let destination = unlinked_exists(self.path)?;
        if (backup && !self.previous) || (self.previous && !backup && !destination) {
            return Err(recovery_conflict(self.path));
        }
        if !next {
            if !destination || (self.previous && !backup) {
                return Err(io::Error::other(
                    "The incomplete round-trip output no longer matches its journal.",
                ));
            }
            if fingerprint(self.path)? != installed_hash {
                return Err(recovery_conflict(self.path));
            }
        } else if destination
            && (backup || (!self.previous && fingerprint(&self.next)? != installed_hash))
        {
            return Err(recovery_conflict(self.path));
        }
        Ok(Rollback {
            remove_installed: !next,
            restore_backup: backup,
        })
    }

    fn rollback(&self, plan: Rollback) -> Result<(), io::Error> {
        if plan.remove_installed {
            move_new_directory(self.path, &self.next)?;
        }
        if plan.restore_backup {
            move_new_directory(&self.backup, self.path)?;
        }
        Ok(())
    }
}

fn recovery_conflict(path: &Path) -> io::Error {
    io::Error::other(format!(
        "Round-trip recovery found an output changed after interruption: '{}'. Previous outputs were kept in the recovery workspace.",
        path.display(),
    ))
}

fn fingerprint(path: &Path) -> Result<String, io::Error> {
    let mut hash = Sha256::new();
    let mut budget = FingerprintBudget {
        remaining: MAX_EXISTING_SIDECAR,
        entries: 50_100,
        buffer: vec![0; 64 * 1024],
    };
    fingerprint_entry(path, &mut hash, &mut budget, 0)?;
    Ok(hex_digest(&hash.finalize()))
}

struct FingerprintBudget {
    remaining: u64,
    entries: usize,
    buffer: Vec<u8>,
}

fn fingerprint_entry(
    path: &Path,
    hash: &mut Sha256,
    budget: &mut FingerprintBudget,
    depth: usize,
) -> Result<(), io::Error> {
    budget.entries = budget
        .entries
        .checked_sub(1)
        .ok_or_else(|| io::Error::other("The sidecar inventory exceeds its recovery limit."))?;
    let metadata = fs::symlink_metadata(path)?;
    if depth > 64 || is_link(&metadata) {
        return Err(io::Error::other(
            "A round-trip fingerprint cannot follow linked or deeply nested paths.",
        ));
    }
    if metadata.is_file() {
        hash.update(b"f");
        let size = metadata.len();
        budget.remaining = budget
            .remaining
            .checked_sub(size)
            .ok_or_else(|| io::Error::other("The sidecar exceeds its recovery size limit."))?;
        hash.update(size.to_le_bytes());
        let mut file = File::open(path)?.take(size + 1);
        let mut seen = 0u64;
        loop {
            let count = file.read(&mut budget.buffer)?;
            if count == 0 {
                break;
            }
            seen += count as u64;
            hash.update(&budget.buffer[..count]);
        }
        if seen != size {
            return Err(recovery_conflict(path));
        }
    } else if metadata.is_dir() {
        hash.update(b"d");
        let mut children = Vec::new();
        for entry in fs::read_dir(path)? {
            if children.len() == budget.entries {
                return Err(io::Error::other(
                    "The sidecar inventory exceeds its recovery limit.",
                ));
            }
            children.push(entry?.file_name());
        }
        children.sort_unstable();
        hash.update((children.len() as u64).to_le_bytes());
        for name in children {
            let encoded = name
                .to_str()
                .ok_or_else(|| io::Error::other("A sidecar member does not have a UTF-8 name."))?;
            hash.update((encoded.len() as u64).to_le_bytes());
            hash.update(encoded.as_bytes());
            fingerprint_entry(&path.join(name), hash, budget, depth + 1)?;
        }
    } else {
        return Err(io::Error::other(
            "A sidecar fingerprint requires a file or directory.",
        ));
    }
    Ok(())
}

fn metadata(path: &Path) -> Result<Option<Metadata>, io::Error> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn unlinked_exists(path: &Path) -> Result<bool, io::Error> {
    if let Some(metadata) = metadata(path)? {
        if is_link(&metadata) {
            return Err(io::Error::other(
                "A round-trip recovery path is a symbolic link or reparse point.",
            ));
        }
        Ok(true)
    } else {
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_during_staging_preserves_previous_pair() {
        use crate::cancellation::{was_cancelled, Token};

        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source.docx");
        let projection = temp.path().join("source.md");
        let sidecar = temp.path().join("source.drmd");
        fs::write(&source, b"original source").unwrap();
        let manifest =
            br#"{"schema_version":"1.1","document_id":"old","source":{"sha256":"original"}}"#;
        publish(
            &source,
            &projection,
            &sidecar,
            b"old markdown",
            std::iter::once(("manifest.json", manifest.as_slice())),
            SidecarForm::Directory,
            false,
        )
        .unwrap();

        let token = Token::default();
        let cancelled_parts = std::iter::once(("manifest.json", b"new package".as_slice()))
            .inspect(|_| token.cancel());
        let error = token
            .run(|| {
                publish(
                    &source,
                    &projection,
                    &sidecar,
                    b"new markdown",
                    cancelled_parts,
                    SidecarForm::Directory,
                    true,
                )
            })
            .unwrap_err();
        assert!(was_cancelled(&error));
        assert_eq!(fs::read(projection).unwrap(), b"old markdown");
        assert_eq!(fs::read(sidecar.join("manifest.json")).unwrap(), manifest);
        assert_eq!(fs::read(source).unwrap(), b"original source");
        assert!(!fs::read_dir(temp.path()).unwrap().any(|item| {
            item.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".docredock-stage-")
        }));
    }

    fn interrupted_sidecar(directory: &Path, installed: bool) -> (PathBuf, PathBuf) {
        let sidecar = directory.join("doc.drmd");
        let (active, _) = sidecar_paths(directory, "doc.drmd");
        fs::create_dir(&active).unwrap();
        let backup = active.join("previous.drmd");
        fs::create_dir(&backup).unwrap();
        fs::write(backup.join("member"), b"directory contents").unwrap();
        let next = active.join("next.drmd");
        fs::write(&next, b"archive contents").unwrap();
        let old_hash = fingerprint(&backup).unwrap();
        let new_hash = fingerprint(&next).unwrap();
        fs::write(
            active.join(JOURNAL),
            format!("{SIDECAR_FORM}\ndoc.drmd\n{old_hash}\n{new_hash}\n"),
        )
        .unwrap();
        if installed {
            move_new_directory(&next, &sidecar).unwrap();
        }
        (sidecar, active)
    }

    #[test]
    fn resumes_sidecar_exchange_from_either_interrupted_rename() {
        for installed in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let (sidecar, active) = interrupted_sidecar(temp.path(), installed);
            let entries = replace_sidecar(&sidecar, SidecarForm::Directory, |next| {
                assert_eq!(fs::read(sidecar.join("member"))?, b"directory contents");
                fs::write(next, b"verified archive")?;
                Ok(1)
            })
            .unwrap();
            assert_eq!(entries, 1);
            assert_eq!(fs::read(&sidecar).unwrap(), b"verified archive");
            assert!(!active.exists());
        }
    }

    #[test]
    fn sidecar_recovery_keeps_external_changes_and_backup() {
        for installed in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let (sidecar, active) = interrupted_sidecar(temp.path(), installed);
            fs::write(&sidecar, b"external edit").unwrap();
            let result = replace_sidecar(&sidecar, SidecarForm::Directory, |_| {
                panic!("recovery must refuse a conflict")
            });
            assert!(result.is_err());
            assert_eq!(fs::read(&sidecar).unwrap(), b"external edit");
            assert_eq!(
                fs::read(active.join("previous.drmd/member")).unwrap(),
                b"directory contents"
            );
        }
    }

    #[test]
    fn sidecar_exchange_refuses_changes_during_staging() {
        let temp = tempfile::tempdir().unwrap();
        let sidecar = temp.path().join("doc.drmd");
        fs::write(&sidecar, b"old archive").unwrap();
        let result = replace_sidecar(&sidecar, SidecarForm::Zip, |next| {
            fs::write(&sidecar, b"external edit")?;
            fs::create_dir(next)?;
            Ok(0)
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&sidecar).unwrap(), b"external edit");
        assert!(!sidecar_paths(temp.path(), "doc.drmd").0.exists());
    }

    #[test]
    fn missing_sidecar_does_not_create_a_lock() {
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("missing.drmd");
        let result = replace_sidecar(&sidecar, SidecarForm::Zip, |_| {
            panic!("missing input must fail before staging")
        });
        assert!(result.is_err());
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[test]
    fn stale_lock_file_never_blocks_a_new_writer() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("stale.lock");
        fs::write(&path, "prior process").unwrap();
        let lock = acquire(&path).unwrap();
        assert!(matches!(acquire(&path), Err(Error::Exists(_))));
        drop(lock);
        assert!(path.is_file());
        let _new = acquire(&path).unwrap();
    }

    #[test]
    fn fresh_pair_rollback_leaves_a_late_unmanaged_output_in_place() {
        let temp = tempfile::tempdir().unwrap();
        let projection = temp.path().join("report.md");
        let sidecar = temp.path().join("report.drmd");
        let active = temp.path().join("active");
        fs::create_dir(&active).unwrap();
        let previous = Previous {
            projection: false,
            sidecar: false,
        };
        let [sidecar_slot, projection_slot] = slots(&active, &projection, &sidecar, previous);
        fs::write(&sidecar_slot.next, "generated sidecar").unwrap();
        fs::write(&projection_slot.next, "generated projection").unwrap();
        let fingerprints = Fingerprints {
            projection: fingerprint(&projection_slot.next).unwrap(),
            sidecar: fingerprint(&sidecar_slot.next).unwrap(),
        };
        fs::write(
            active.join(JOURNAL),
            journal("report.md", "report.drmd", previous, &fingerprints),
        )
        .unwrap();

        sidecar_slot.install().unwrap();
        fs::write(&projection, "existing work").unwrap();
        assert!(projection_slot.install().is_err());
        recover(&active, &projection, &sidecar).unwrap();
        assert_eq!(fs::read_to_string(&projection).unwrap(), "existing work");
        assert!(!sidecar.exists());
        assert!(!active.exists());
    }

    #[test]
    fn recovers_an_interrupted_pair_before_the_next_export() {
        let root = tempfile::tempdir().unwrap();
        let projection = root.path().join("doc.md");
        let sidecar = root.path().join("doc.drmd");
        let active = root.path().join("active");
        fs::create_dir(&active).unwrap();
        fs::write(&projection, "old text").unwrap();
        fs::write(&sidecar, "old source").unwrap();
        fs::write(active.join("next.md"), "new text").unwrap();
        fs::write(active.join("next.drmd"), "new source").unwrap();
        let previous = Previous {
            projection: true,
            sidecar: true,
        };
        let fingerprints = Fingerprints {
            projection: fingerprint(&active.join("next.md")).unwrap(),
            sidecar: fingerprint(&active.join("next.drmd")).unwrap(),
        };
        fs::write(
            active.join(JOURNAL),
            journal("doc.md", "doc.drmd", previous, &fingerprints),
        )
        .unwrap();
        let slots = slots(&active, &projection, &sidecar, previous);
        slots[0].install().unwrap();
        fs::rename(&projection, active.join("previous.md")).unwrap();
        assert!(!projection.exists());
        assert_eq!(fs::read_to_string(&sidecar).unwrap(), "new source");

        // Simulate dying halfway through a rollback and restarting again.
        let plan = slots[1].plan_rollback(&fingerprints.projection).unwrap();
        slots[1].rollback(plan).unwrap();
        recover(&active, &projection, &sidecar).unwrap();
        assert!(!active.exists());
        assert_eq!(fs::read_to_string(&projection).unwrap(), "old text");
        assert_eq!(fs::read_to_string(&sidecar).unwrap(), "old source");
        recover(&active, &projection, &sidecar).unwrap();
    }

    #[test]
    fn recovery_preserves_changed_output_and_both_backups() {
        let root = tempfile::tempdir().unwrap();
        let projection = root.path().join("doc.md");
        let sidecar = root.path().join("doc.drmd");
        let active = root.path().join("active");
        fs::create_dir_all(active.join("next.drmd/source")).unwrap();
        fs::create_dir_all(sidecar.join("source")).unwrap();
        fs::write(&projection, "old text").unwrap();
        fs::write(sidecar.join("source/original.docx"), "old source").unwrap();
        fs::write(active.join("next.md"), "new text").unwrap();
        fs::write(active.join("next.drmd/source/original.docx"), "new source").unwrap();
        let previous = Previous {
            projection: true,
            sidecar: true,
        };
        let fingerprints = Fingerprints {
            projection: fingerprint(&active.join("next.md")).unwrap(),
            sidecar: fingerprint(&active.join("next.drmd")).unwrap(),
        };
        fs::write(
            active.join(JOURNAL),
            journal("doc.md", "doc.drmd", previous, &fingerprints),
        )
        .unwrap();
        let slots = slots(&active, &projection, &sidecar, previous);
        slots[0].install().unwrap();
        fs::rename(&projection, active.join("previous.md")).unwrap();

        fs::write(sidecar.join("source/original.docx"), "own source").unwrap();
        assert!(recover(&active, &projection, &sidecar)
            .unwrap_err()
            .to_string()
            .contains("changed after interruption"));
        assert_eq!(
            fs::read_to_string(sidecar.join("source/original.docx")).unwrap(),
            "own source"
        );
        assert_eq!(
            fs::read_to_string(active.join("previous.drmd/source/original.docx")).unwrap(),
            "old source"
        );
        assert_eq!(
            fs::read_to_string(active.join("previous.md")).unwrap(),
            "old text"
        );
        assert!(!projection.exists());
    }
}
