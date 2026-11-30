mod cargo;
mod report;

use report::{lock_paths, read_packages, violations, Allowlist, PackageRef};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

fn main() -> ExitCode {
    match run(std::env::args_os().skip(1)) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("License audit failed: {error}");
            ExitCode::from(2)
        }
    }
}

fn run(args: impl Iterator<Item = OsString>) -> Result<u8, Box<dyn std::error::Error>> {
    let (mut root, mut path, mut output) = (None, None, None);
    let mut cargo_distribution = false;
    let mut args = args;
    while let Some(argument) = args.next() {
        let (name, value) = argument
            .to_str()
            .and_then(|value| value.split_once('='))
            .map_or((argument.as_os_str(), None), |(name, value)| {
                (name.as_ref(), Some(PathBuf::from(value)))
            });
        if name == "--cargo-distribution" {
            if value.is_some() || cargo_distribution {
                return Err("Specify --cargo-distribution once, without a value.".into());
            }
            cargo_distribution = true;
            continue;
        }
        let target = match name.to_str() {
            Some("--root") => &mut root,
            Some("--allowlist") => &mut path,
            Some("--output") => &mut output,
            _ => return Err(format!("Unknown option '{}'.", argument.to_string_lossy()).into()),
        };
        let value = value
            .or_else(|| args.next().map(PathBuf::from))
            .filter(|path| !path.as_os_str().is_empty())
            .ok_or("Expected a path after the option.")?;
        if target.replace(value).is_some() {
            return Err("Specify each option only once.".into());
        }
    }
    let root = std::path::absolute(root.unwrap_or_else(|| PathBuf::from(".")))?;
    let path = path.unwrap_or_else(|| root.join("licenses/allowlist.json"));
    let allowlist = Allowlist::read(&fs::read(&path)?)?;
    let mut locks = lock_paths(&root)?;
    let packages = read_packages(&root, &locks)?;
    let mut problems = violations(&packages, &allowlist);
    if cargo_distribution {
        let audit = cargo::audit(&root, &allowlist.allowed_licenses)?;
        println!(
            "Cargo distribution audit: {} locked dependency package(s), {} license violation(s).",
            audit.dependencies,
            audit.violations.len()
        );
        problems.extend(audit.violations);
        locks.extend(cargo::inputs(&root));
    }
    if let Some(output) = output {
        let output = std::path::absolute(output)?;
        let output = if output
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
        {
            output
        } else {
            output.join("sbom.cdx.json")
        };
        let mut text = serde_json::to_string_pretty(&bom(&packages, &allowlist))?;
        text.push('\n');
        publish_sbom(
            &output,
            std::iter::once(path.as_path()).chain(locks.iter().map(PathBuf::as_path)),
            text.as_bytes(),
        )?;
        println!("SBOM: {}", output.display());
    }
    for problem in &problems {
        eprintln!("{problem}");
    }
    println!(
        "License audit: {} package reference(s), {} source data item(s), {} violation(s).",
        packages.len(),
        allowlist.source_data.as_ref().map_or(0, Vec::len),
        problems.len()
    );
    Ok(u8::from(!problems.is_empty()))
}

fn publish_sbom<'a>(
    output: &Path,
    inputs: impl Iterator<Item = &'a Path>,
    bytes: &[u8],
) -> io::Result<()> {
    match fs::symlink_metadata(output) {
        Ok(metadata) => {
            if !metadata.file_type().is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "SBOM output needs a regular file",
                ));
            }
            for input in inputs {
                if same_file::is_same_file(input, output)? {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "SBOM output would replace an audit input",
                    ));
                }
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let parent = output.parent().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "SBOM output needs a file name")
    })?;
    fs::create_dir_all(parent)?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    staged.write_all(bytes)?;
    staged.as_file().sync_all()?;
    staged.persist(output).map_err(|error| error.error)?;
    Ok(())
}

fn percent_escape(value: &str) -> String {
    use std::fmt::Write;
    let mut result = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            result.push(char::from(byte));
        } else {
            write!(result, "%{byte:02X}").unwrap();
        }
    }
    result
}

fn bom(packages: &[PackageRef], allowlist: &Allowlist) -> Value {
    let mut components = Vec::new();
    let mut joined = Vec::new();
    for package in packages {
        if let Some(item) = allowlist.packages.iter().find(|item| {
            item.id.eq_ignore_ascii_case(&package.id) && item.version == package.version
        }) {
            let purl = format!(
                "pkg:nuget/{}@{}",
                item.id.to_ascii_lowercase(),
                item.version
            );
            joined.push((
                item.id.as_str(),
                item.version.as_str(),
                item.license.as_str(),
                json!({
                    "type": "library", "name": item.id, "version": item.version, "purl": purl,
                    "bom-ref": purl, "licenses": [{"license": {"id": item.license}}]
                }),
            ));
        }
    }
    for item in allowlist.source_data.iter().flatten() {
        let purl = format!(
            "pkg:generic/{}@{}",
            percent_escape(&item.id),
            percent_escape(&item.version)
        );
        let mut component = json!({
            "type": "data", "name": item.id, "version": item.version, "purl": purl,
            "bom-ref": purl, "licenses": [{"license": {"id": item.license}}],
            "externalReferences": [{"type": "distribution", "url": item.source}],
        });
        if let Some(digest) = &item.sha256 {
            component["hashes"] = json!([{"alg": "SHA-256", "content": digest}]);
        }
        joined.push((
            item.id.as_str(),
            item.version.as_str(),
            item.license.as_str(),
            component,
        ));
    }
    joined.sort_by_cached_key(|(name, version, _, _)| (name.to_ascii_lowercase(), *version));
    let mut digest = Sha256::new();
    for (index, (name, version, license, component)) in joined.into_iter().enumerate() {
        if index != 0 {
            digest.update(b"\n");
        }
        digest.update(format!("{name}|{version}|{license}"));
        components.push(component);
    }
    let digest = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let serial = format!(
        "urn:uuid:{}-{}-{}-{}-{}",
        &digest[..8],
        &digest[8..12],
        &digest[12..16],
        &digest[16..20],
        &digest[20..32]
    );
    json!({
        "bomFormat": "CycloneDX", "specVersion": "1.5", "serialNumber": serial,
        "version": 1, "components": components,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflicting_package_entries_cannot_diverge_from_the_sbom() {
        let input = br#"{"allowedLicenses":["MIT"],"packages":[
            {"id":"Part","version":"1","license":"Unknown"},
            {"id":"part","version":"1","license":"MIT"}
        ]}"#;
        let error = Allowlist::read(input).err().unwrap();
        assert!(error.to_string().contains("duplicate allowlist package"));
    }

    #[test]
    fn sbom_replacement_protects_audit_inputs_and_hard_links() {
        let directory = tempfile::tempdir().unwrap();
        let input = directory.path().join("packages.lock.json");
        let alias = directory.path().join("alias.json");
        let output = directory.path().join("sbom.json");
        fs::write(&input, b"unchanged").unwrap();
        fs::hard_link(&input, &alias).unwrap();
        for forbidden in [&input, &alias] {
            assert!(publish_sbom(forbidden, [input.as_path()].into_iter(), b"SBOM").is_err());
        }
        assert_eq!(fs::read(&input).unwrap(), b"unchanged");
        publish_sbom(&output, [input.as_path()].into_iter(), b"first").unwrap();
        publish_sbom(&output, [input.as_path()].into_iter(), b"second").unwrap();
        assert_eq!(fs::read(output).unwrap(), b"second");
    }

    #[test]
    fn package_scan_deduplicates_fails_on_malformed_locks_and_skips_build_outputs() {
        let scratch = tempfile::tempdir().unwrap();
        let source = scratch.path().join("src");
        fs::create_dir_all(source.join("target")).unwrap();
        fs::write(source.join("target/packages.lock.json"), b"invalid").unwrap();
        let lock = source.join("packages.lock.json");
        fs::write(
            &lock,
            br#"{"dependencies":{
            "net9.0":{"P":{"type":"Direct","resolved":"1"},"child":{"type":"Project"}},
            "net10.0":{"p":{"type":"Transitive","resolved":"1"},"Missing":{"type":"Direct"}}
        }}"#,
        )
        .unwrap();
        let locks = lock_paths(scratch.path()).unwrap();
        let packages = read_packages(scratch.path(), &locks).unwrap();
        assert_eq!(packages.len(), 2);
        let allowlist = Allowlist::read(
            br#"{"allowedLicenses":["MIT"],"packages":[
            {"id":"P","version":"1","license":"mit"}
        ]}"#,
        )
        .unwrap();
        let problems = violations(&packages, &allowlist);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("LIC001") && problems[0].contains("Missing"));
        fs::write(&lock, br#"{"dependencies":{"net9.0":[]}}"#).unwrap();
        assert!(read_packages(scratch.path(), &locks).is_err());
    }

    #[test]
    fn checks_source_metadata_and_generates_a_stable_sbom() {
        let mut source = json!({
            "id":"data/set", "version":"1 α", "license":"MIT",
            "source":"https://example.invalid/release", "sha256":"0".repeat(64)
        });
        let mut configuration = json!({
            "allowedLicenses":["MIT"], "packages":[], "sourceData":[source.clone()]
        });
        let allowlist: Allowlist = serde_json::from_value(configuration.clone()).unwrap();
        assert!(violations(&[], &allowlist).is_empty());
        let first = bom(&[], &allowlist);
        assert_eq!(first, bom(&[], &allowlist));
        assert_eq!(
            first["components"][0]["purl"],
            "pkg:generic/data%2Fset@1%20%CE%B1"
        );
        assert_eq!(first["components"][0]["hashes"][0]["alg"], "SHA-256");
        source["id"] = json!("DATA/SET");
        source["license"] = json!("Unknown");
        source["source"] = json!("https:///invalid");
        source["sha256"] = json!("wrong");
        configuration["sourceData"]
            .as_array_mut()
            .unwrap()
            .push(source);
        let allowlist: Allowlist = serde_json::from_value(configuration).unwrap();
        let violations = violations(&[], &allowlist);
        assert_eq!(violations.len(), 3);
        for code in ["LIC005", "LIC006", "LIC007"] {
            assert!(violations
                .iter()
                .any(|violation| violation.starts_with(code)));
        }
    }
}
