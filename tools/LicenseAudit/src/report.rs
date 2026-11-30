use serde::{de::DeserializeOwned, Deserialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Allowlist {
    pub(super) allowed_licenses: Vec<String>,
    pub(super) packages: Vec<AllowedPackage>,
    pub(super) source_data: Option<Vec<SourceData>>,
}

impl Allowlist {
    pub(super) fn read(bytes: &[u8]) -> io::Result<Self> {
        let list: Self = decode(bytes)?;
        let mut identities = HashSet::new();
        for package in &list.packages {
            if !identities.insert((package.id.to_ascii_lowercase(), package.version.as_str())) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "duplicate allowlist package {} {}",
                        package.id, package.version
                    ),
                ));
            }
        }
        Ok(list)
    }
}

#[derive(Deserialize)]
pub(super) struct AllowedPackage {
    pub(super) id: String,
    pub(super) version: String,
    pub(super) license: String,
}

#[derive(Deserialize)]
pub(super) struct SourceData {
    pub(super) id: String,
    pub(super) version: String,
    pub(super) license: String,
    pub(super) source: String,
    pub(super) sha256: Option<String>,
}

pub(super) struct PackageRef {
    pub(super) id: String,
    pub(super) version: String,
    lock: PathBuf,
}

#[derive(Deserialize)]
struct Lock {
    #[serde(default)]
    dependencies: BTreeMap<String, BTreeMap<String, Dependency>>,
}

#[derive(Deserialize)]
struct Dependency {
    #[serde(rename = "type")]
    kind: Option<String>,
    resolved: Option<String>,
}

pub(super) fn decode<T: DeserializeOwned>(bytes: &[u8]) -> io::Result<T> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    if bytes
        .iter()
        .copied()
        .find(|byte| !byte.is_ascii_whitespace())
        != Some(b'{')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a JSON object",
        ));
    }
    serde_json::from_slice(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn collect_locks(root: &Path, paths: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        if [".git", "bin", "obj", "target"]
            .iter()
            .any(|part| name == *part)
        {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            continue;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if entry.metadata()?.file_attributes() & 0x400 != 0 {
                continue;
            }
        }
        if kind.is_dir() {
            collect_locks(&entry.path(), paths)?;
        } else if kind.is_file() && name == "packages.lock.json" {
            paths.push(entry.path());
        }
    }
    Ok(())
}

pub(super) fn lock_paths(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    collect_locks(&root.join("src"), &mut paths)?;
    paths.sort_unstable();
    Ok(paths)
}

pub(super) fn read_packages(root: &Path, paths: &[PathBuf]) -> io::Result<Vec<PackageRef>> {
    let mut seen = HashSet::new();
    let mut packages = Vec::new();
    for path in paths {
        let lock: Lock = decode(&fs::read(path)?).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: {error}", path.display()),
            )
        })?;
        let relative = path.strip_prefix(root).unwrap_or(path);
        for entries in lock.dependencies.into_values() {
            for (id, dependency) in entries {
                if dependency
                    .kind
                    .is_some_and(|kind| kind.eq_ignore_ascii_case("project"))
                {
                    continue;
                }
                let version = dependency.resolved.unwrap_or_default();
                if seen.insert((id.to_ascii_lowercase(), version.clone())) {
                    packages.push(PackageRef {
                        id,
                        version,
                        lock: relative.to_owned(),
                    });
                }
            }
        }
    }
    packages.sort_by_cached_key(|entry| (entry.id.to_ascii_lowercase(), entry.version.clone()));
    Ok(packages)
}

fn https_source(value: &str) -> bool {
    let Some((scheme, location)) = value.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("https")
        || value
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
    {
        return false;
    }
    let authority = location.split(['/', '?', '#']).next().unwrap_or_default();
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let Some((address, suffix)) = v6.split_once(']') else {
            return false;
        };
        if address.parse::<std::net::Ipv6Addr>().is_err() {
            return false;
        }
        (address, suffix)
    } else {
        let host = authority.split(':').next().unwrap_or_default();
        if !host.trim_end_matches('.').split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        }) {
            return false;
        }
        (host, &authority[host.len()..])
    };
    !host.is_empty()
        && (port.is_empty()
            || port.strip_prefix(':').is_some_and(|port| {
                port.bytes().all(|byte| byte.is_ascii_digit()) && port.parse::<u16>().is_ok()
            }))
}

pub(super) fn violations(packages: &[PackageRef], allowlist: &Allowlist) -> Vec<String> {
    let licenses: HashSet<_> = allowlist
        .allowed_licenses
        .iter()
        .map(|value| value.to_ascii_lowercase())
        .collect();
    let allowed = |license: &str| licenses.contains(&license.to_ascii_lowercase());
    let definitions: HashMap<_, _> = allowlist
        .packages
        .iter()
        .map(|package| {
            (
                (package.id.to_ascii_lowercase(), package.version.as_str()),
                package.license.as_str(),
            )
        })
        .collect();
    let mut violations = Vec::new();
    for PackageRef { id, version, lock } in packages {
        if version.trim().is_empty() {
            violations.push(format!(
                "LIC001: Package '{id}' has no resolved version ({}).",
                lock.display()
            ));
            continue;
        }
        match definitions.get(&(id.to_ascii_lowercase(), version.as_str())) {
            None => violations.push(format!(
                "LIC002: Package {id} {version} is not in the explicit allowlist."
            )),
            Some(license) if license.trim().is_empty() => violations.push(format!(
                "LIC003: Package {id} {version} has an unknown license."
            )),
            Some(license) if !allowed(license) => violations.push(format!(
                "LIC004: Package {id} {version} uses non-permitted license '{license}'."
            )),
            _ => {}
        }
    }
    let mut ids = HashSet::new();
    for item in allowlist.source_data.iter().flatten() {
        let id = &item.id;
        if id.trim().is_empty()
            || item.version.trim().is_empty()
            || !ids.insert(id.to_ascii_lowercase())
            || !https_source(&item.source)
        {
            violations.push(format!(
                "LIC005: Source data '{id}' requires a unique ID, version and HTTPS source."
            ));
        }
        if item.license.trim().is_empty() || !allowed(&item.license) {
            violations.push(format!(
                "LIC006: Source data '{id}' uses unknown or non-permitted license '{}'.",
                item.license
            ));
        }
        if item
            .sha256
            .as_ref()
            .is_some_and(|value| value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            violations.push(format!(
                "LIC007: Source data '{id}' has an invalid SHA-256."
            ));
        }
    }
    violations
}
