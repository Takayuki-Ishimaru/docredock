use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub const EXTENSIONS: [&str; 4] = ["docx", "xlsx", "pptx", "pdf"];

pub struct Source {
    pub path: PathBuf,
    pub sheets: Vec<String>,
    identity: PathBuf,
}

#[derive(Default)]
pub struct Imported {
    pub duplicates: usize,
    pub rejected: Vec<PathBuf>,
}

pub fn add_sources(
    selected: &mut Vec<Source>,
    paths: impl IntoIterator<Item = PathBuf>,
) -> Imported {
    let mut imported = Imported::default();
    let mut identities = selected
        .iter()
        .map(|source| source.identity.clone())
        .collect::<HashSet<_>>();
    for path in paths {
        if !EXTENSIONS
            .iter()
            .any(|extension| has_extension(&path, extension))
            || !path.is_file()
        {
            imported.rejected.push(path);
            continue;
        }
        let Ok(identity) = path.canonicalize() else {
            imported.rejected.push(path);
            continue;
        };
        if !identities.insert(identity.clone()) {
            imported.duplicates += 1;
        } else {
            selected.push(Source {
                path,
                identity,
                sheets: Vec::new(),
            });
        }
    }
    imported
}

pub(crate) fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension()
        .is_some_and(|value| value.eq_ignore_ascii_case(extension))
}

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adding_an_existing_file_twice_does_not_queue_it_twice() {
        let directory = tempfile::tempdir().unwrap();
        let test_input = directory.path().join("重複.docx");
        std::fs::write(&test_input, []).unwrap();
        let mut sources = Vec::new();
        let imported = add_sources(
            &mut sources,
            [
                test_input.clone(),
                test_input,
                PathBuf::from("unsupported.txt"),
            ],
        );
        assert_eq!(sources.len(), 1);
        assert_eq!(imported.duplicates, 1);
        assert_eq!(imported.rejected, [PathBuf::from("unsupported.txt")]);
    }
}
