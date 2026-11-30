use std::{
    fs::{self, File, Metadata, OpenOptions, TryLockError},
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde_json::Value;

use crate::{cancellation, restore::move_new_directory, Error, MAX_FILE_BYTES};

pub(super) struct Destination {
    source: PathBuf,
    target: PathBuf,
    overwrite: bool,
}

impl Destination {
    pub(super) fn new(source: &Path, target: &Path, overwrite: bool) -> Result<Self, Error> {
        let file_name = target.file_name().ok_or(Error::InvalidInput(
            "The review output needs a directory name.",
        ))?;
        if target == Path::new("-") {
            return Err(Error::InvalidInput(
                "The review output needs a directory name.",
            ));
        }
        let source = std::path::absolute(source)?;
        let directory = parent(target);
        if metadata(target)?.is_some() {
            let resolved = fs::canonicalize(directory)?.join(file_name);
            existing(&source, &resolved, overwrite)?;
        }
        fs::create_dir_all(directory)?;
        let target = fs::canonicalize(directory)?.join(file_name);
        existing(&source, &target, overwrite)?;
        Ok(Self {
            source,
            target,
            overwrite,
        })
    }

    pub(super) fn stage(&self) -> Result<Stage, Error> {
        let temp = tempfile::Builder::new()
            .prefix(".docredock-review-")
            .tempdir_in(parent(&self.target))?;
        let next = temp.path().join("next");
        fs::create_dir(&next)?;
        fs::create_dir(next.join("sheets"))?;
        fs::create_dir(next.join("assets"))?;
        Ok(Stage {
            temp,
            next,
            bytes: 0,
        })
    }

    fn lock(&self) -> Result<File, Error> {
        // All Rust exporters using --force serialize through one lock inode. The
        // inode stays available across invocations, including after a crash.
        let basename = self
            .target
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        let basename = if cfg!(any(windows, target_os = "macos")) {
            basename.to_lowercase()
        } else {
            basename.into_owned()
        };
        let name = format!(
            ".docredock-review-lock-{}",
            super::hash(basename.as_bytes())
        );
        let path = parent(&self.target).join(name);
        if metadata(&path)?.is_some_and(|info| !info.is_file() || link(&info)) {
            return Err(Error::InvalidInput(
                "The review output lock must be a regular file.",
            ));
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(TryLockError::WouldBlock) => Err(Error::Exists(self.target.clone())),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }
}

pub(super) struct Stage {
    temp: tempfile::TempDir,
    next: PathBuf,
    bytes: u64,
}

impl Stage {
    pub(super) fn write(&mut self, relative: impl AsRef<Path>, bytes: &[u8]) -> Result<(), Error> {
        cancellation::checkpoint()?;
        self.bytes = self
            .bytes
            .checked_add(bytes.len() as u64)
            .filter(|size| *size <= MAX_FILE_BYTES)
            .ok_or(Error::Unsupported(
                "The workbook review exceeds the output size limit.",
            ))?;
        let path = self.next.join(relative);
        let mut handle = File::create_new(path)?;
        handle.write_all(bytes)?;
        handle.sync_all()?;
        Ok(())
    }

    pub(super) fn write_json(&mut self, relative: &str, value: &Value) -> Result<(), Error> {
        let mut bytes =
            serde_json::to_vec(value).map_err(|error| Error::InvalidDocument(error.into()))?;
        bytes.push(b'\n');
        self.write(relative, &bytes)
    }

    pub(super) fn publish(self, destination: Destination) -> Result<u64, Error> {
        cancellation::checkpoint()?;
        let _lock = if destination.overwrite {
            Some(destination.lock()?)
        } else {
            None
        };
        let existing = existing(
            &destination.source,
            &destination.target,
            destination.overwrite,
        )?;
        cancellation::checkpoint()?;
        let target = &destination.target;
        let Some(old) = existing else {
            move_new_directory(&self.next, target).map_err(|error| {
                if error.kind() == io::ErrorKind::AlreadyExists
                    || fs::symlink_metadata(target).is_ok()
                {
                    Error::Exists(target.clone())
                } else {
                    error.into()
                }
            })?;
            return Ok(self.bytes);
        };
        let previous = self.temp.path().join("previous");
        move_to_backup(target, &previous, old.is_dir())?;
        if let Err(error) = move_new_directory(&self.next, target) {
            // Never clobber a destination independently created after the backup.
            let rollback = if old.is_dir() {
                move_new_directory(&previous, target)
            } else {
                fs::hard_link(&previous, target)
            };
            if let Err(rollback) = rollback {
                let recovery = self.temp.keep();
                return Err(io::Error::other(format!(
                    "Review publication failed: {error}. Rollback failed: {rollback}. The previous output remains in '{}'.",
                    recovery.join("previous").display()
                )).into());
            }
            return Err(error.into());
        }
        Ok(self.bytes)
    }
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn metadata(path: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(info) => Ok(Some(info)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn existing(source: &Path, target: &Path, overwrite: bool) -> Result<Option<Metadata>, Error> {
    let Some(info) = metadata(target)? else {
        return Ok(None);
    };
    if !overwrite {
        return Err(Error::Exists(target.to_owned()));
    }
    if link(&info) || !info.is_dir() && !info.is_file() {
        return Err(Error::InvalidInput(
            "A review output cannot replace a filesystem link or special file.",
        ));
    }
    let resolved_source = fs::canonicalize(source)?;
    for path in [source, resolved_source.as_path()] {
        for ancestor in path.ancestors() {
            if same_file::is_same_file(ancestor, target)? {
                return Err(Error::InvalidInput("A review output cannot replace its source or a directory containing the source."));
            }
        }
    }
    Ok(Some(info))
}

fn link(info: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        info.file_attributes() & REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    info.file_type().is_symlink()
}

fn move_to_backup(target: &Path, previous: &Path, directory: bool) -> io::Result<()> {
    if directory {
        move_new_directory(target, previous)
    } else {
        fs::rename(target, previous)
    }
}
