#[path = "../../../tools/LicenseAudit/src/report.rs"]
#[allow(dead_code)]
mod report;

use std::{
    ffi::OsString,
    fs,
    io::{self, Write},
    path::Path,
};

const ALLOWLIST: &[u8] = include_bytes!("../../../licenses/allowlist.json");

pub(crate) fn run(args: &[OsString], out: &mut impl Write, err: &mut impl Write) -> io::Result<u8> {
    let mut as_json = false;
    let mut verify = false;
    for argument in args {
        match argument.to_str() {
            Some("--json") => as_json = true,
            Some("--verify") => verify = true,
            _ => {
                writeln!(err, "Usage: licenses [--json] [--verify]")?;
                return Ok(2);
            }
        }
    }
    let current = std::env::current_dir()?;
    let root = current.ancestors().find(|path| is_repository(path));
    let bytes = root
        .map(|path| fs::read(path.join("licenses/allowlist.json")))
        .transpose()?;
    let bytes = bytes.as_deref().unwrap_or(ALLOWLIST);
    let allowlist = report::Allowlist::read(bytes)?;
    if as_json {
        out.write_all(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))?;
        if !bytes.ends_with(b"\n") {
            writeln!(out)?;
        }
    } else {
        let mut packages: Vec<_> = allowlist.packages.iter().collect();
        packages.sort_by_cached_key(|package| package.id.to_ascii_lowercase());
        writeln!(out, "Allowlisted dependencies: {}", packages.len())?;
        for entry in packages {
            writeln!(out, "{} {} — {}", entry.id, entry.version, entry.license)?;
        }
        if let Some(data) = &allowlist.source_data {
            writeln!(out, "Bundled source data: {}", data.len())?;
            for entry in data {
                writeln!(
                    out,
                    "{} {} — {} ({})",
                    entry.id, entry.version, entry.license, entry.source
                )?;
            }
        }
    }
    if verify {
        if root.is_none() {
            writeln!(
                err,
                "Bundled source-data license verification requires a Rust source checkout."
            )?;
            return Ok(9);
        }
        let violations = report::violations(&[], &allowlist);
        if !violations.is_empty() {
            for line in violations {
                writeln!(err, "{line}")?;
            }
            return Ok(9);
        }
        if !as_json {
            writeln!(out, "Bundled source-data license verification: passed")?;
        }
    }
    Ok(0)
}

fn is_repository(root: &Path) -> bool {
    root.join("src/DocRedock.App/Cargo.toml").is_file()
        && root.join("licenses/allowlist.json").is_file()
}
