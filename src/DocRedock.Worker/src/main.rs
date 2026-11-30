mod input;
mod request;

use request::Request;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};
use zip::unstable::read::ZipIterable;

const MAX_FILE: u64 = 200 * 1024 * 1024;
const MAX_REQUEST_UTF16: usize = 4_194_304;
const MAX_ENTRIES: usize = 50_000;
const MAX_ENTRY: u64 = 268_435_456;
const MAX_EXPANDED: u64 = 1_073_741_824;

#[derive(Debug)]
struct Fault {
    code: &'static str,
    message: &'static str,
}
type Result<T> = std::result::Result<T, Fault>;
fn fault(code: &'static str, message: &'static str) -> Fault {
    Fault { code, message }
}
fn response(id: &str, ok: bool, code: &str, result: Option<Value>, error: Option<&str>) -> Value {
    let mut v = json!({"id":id,"ok":ok,"code":code});
    if let Some(x) = result {
        v["result"] = x;
    }
    if let Some(x) = error {
        v["error"] = json!(x);
    }
    v
}
fn checked_path(path: Option<&str>) -> Result<PathBuf> {
    let raw = path
        .filter(|x| !x.trim().is_empty())
        .ok_or(fault("PATH_INVALID", "A local input path is required."))?;
    let root_arg = match env::var_os("DRMD_WORKER_ROOT") {
        Some(root) => PathBuf::from(root),
        None => env::current_dir().map_err(|_| fault("IO_ERROR", "Input could not be read."))?,
    };
    let root_lexical = absolute_normalized(&root_arg)?;
    let normalized = absolute_normalized(Path::new(raw))?;
    if !inside(&root_lexical, &normalized) {
        return Err(fault(
            "PATH_INVALID",
            "Input path is outside the worker root.",
        ));
    }
    let metadata = fs::metadata(&normalized).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            fault("NOT_FOUND", "Input file was not found.")
        } else {
            fault("IO_ERROR", "Input could not be read.")
        }
    })?;
    if !metadata.is_file() {
        return Err(fault("NOT_FOUND", "Input file was not found."));
    }
    let below_root = normalized
        .components()
        .count()
        .saturating_sub(root_lexical.components().count());
    for path in normalized.ancestors().take(below_root) {
        let md = fs::symlink_metadata(path)
            .map_err(|_| fault("IO_ERROR", "Input could not be read."))?;
        if md.file_type().is_symlink() || is_reparse(&md) {
            return Err(fault("PATH_INVALID", "Symbolic links are not accepted."));
        }
    }
    let root = fs::canonicalize(root_lexical)
        .map_err(|_| fault("IO_ERROR", "Input could not be read."))?;
    let full =
        fs::canonicalize(normalized).map_err(|_| fault("IO_ERROR", "Input could not be read."))?;
    // Both paths now use the names returned by the filesystem. Preserve case
    // here because a Windows directory can contain case-sensitive names.
    if !full.starts_with(&root) {
        return Err(fault(
            "PATH_INVALID",
            "Input path is outside the worker root.",
        ));
    }
    if metadata.len() > MAX_FILE {
        return Err(fault("TOO_LARGE", "Input exceeds the worker size limit."));
    }
    Ok(full)
}
fn absolute_normalized(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path)
        .map_err(|_| fault("INTERNAL", "Worker failed without exposing input content."))?;
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(p) => normalized.push(p.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(x) => normalized.push(x),
        }
    }
    Ok(normalized)
}
#[cfg(windows)]
fn is_reparse(md: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    md.file_attributes() & 0x400 != 0
}
#[cfg(not(windows))]
fn is_reparse(_: &fs::Metadata) -> bool {
    false
}
#[cfg(windows)]
fn inside(root: &Path, full: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;

    const CSTR_EQUAL: i32 = 2;
    #[link(name = "kernel32")]
    extern "system" {
        fn CompareStringOrdinal(
            left: *const u16,
            left_len: i32,
            right: *const u16,
            right_len: i32,
            ignore_case: i32,
        ) -> i32;
    }

    let mut full = full.components();
    root.components().all(|left| {
        let Some(right) = full.next() else {
            return false;
        };
        if left == right {
            return true;
        }
        let left: Vec<_> = left.as_os_str().encode_wide().collect();
        let right: Vec<_> = right.as_os_str().encode_wide().collect();
        let (Ok(left_len), Ok(right_len)) = (i32::try_from(left.len()), i32::try_from(right.len()))
        else {
            return false;
        };
        // SAFETY: both UTF-16 buffers live through the call and their lengths
        // are supplied explicitly. The ordinal comparison reads their contents.
        unsafe {
            CompareStringOrdinal(left.as_ptr(), left_len, right.as_ptr(), right_len, 1)
                == CSTR_EQUAL
        }
    })
}

#[cfg(not(windows))]
fn inside(root: &Path, full: &Path) -> bool {
    full.starts_with(root)
}
fn read_path(path: Option<&str>, deadline: Option<Instant>) -> Result<Vec<u8>> {
    if deadline.is_some_and(|d| Instant::now() >= d) {
        return Err(fault("TIMEOUT", "Operation timed out."));
    }
    let p = checked_path(path)?;
    let mut f = fs::File::open(p).map_err(|_| fault("IO_ERROR", "Input could not be read."))?;
    let mut b = Vec::new();
    let mut chunk = [0u8; 65536];
    loop {
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(fault("TIMEOUT", "Operation timed out."));
        }
        let n = io::Read::read(&mut f, &mut chunk)
            .map_err(|_| fault("IO_ERROR", "Input could not be read."))?;
        if n == 0 {
            break;
        }
        b.extend_from_slice(&chunk[..n]);
        if b.len() as u64 > MAX_FILE {
            return Err(fault("TOO_LARGE", "Input exceeds the worker size limit."));
        }
    }
    Ok(b)
}
fn hash(b: &[u8]) -> String {
    format!("{:x}", Sha256::digest(b))
}
fn archive<'a>(b: &'a [u8]) -> Result<ZipIterable<io::Cursor<&'a [u8]>>> {
    ZipIterable::try_new(io::Cursor::new(b), Default::default())
        .map_err(|_| fault("MALFORMED", "Central Directory corrupt."))
}
fn safe_name(name: &str) -> bool {
    let n = name.replace('\\', "/");
    !n.starts_with('/')
        && !matches!(
            Path::new(&n).components().next(),
            Some(Component::Prefix(_))
        )
        && !n.split('/').any(|s| s == ".." || s == ".")
}
fn validate_zip(
    z: &mut ZipIterable<io::Cursor<&[u8]>>,
    deadline: Option<Instant>,
) -> Result<(Vec<String>, u64)> {
    let count = z.len();
    if count > MAX_ENTRIES {
        return Err(fault(
            "TOO_LARGE",
            "Package entry count exceeds the worker limit.",
        ));
    }
    let mut names = Vec::with_capacity(count);
    let mut expanded = 0u64;
    let files = z
        .files()
        .map_err(|_| fault("MALFORMED", "Central Directory corrupt."))?;
    for _ in 0..count {
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(fault("TIMEOUT", "Operation timed out."));
        }
        let e = files
            .next()
            .ok_or(fault("MALFORMED", "Central Directory corrupt."))?
            .map_err(|_| fault("MALFORMED", "Central Directory corrupt."))?;
        let name = String::from_utf8_lossy(e.name_raw()).into_owned();
        let size = e.size();
        let compressed = e.compressed_size();
        if !safe_name(&name) {
            return Err(fault(
                "PATH_INVALID",
                "Package contains an unsafe entry path.",
            ));
        }
        expanded = expanded.checked_add(size).ok_or(fault(
            "TOO_LARGE",
            "Package exceeds worker expansion limits.",
        ))?;
        if size > MAX_ENTRY
            || expanded > MAX_EXPANDED
            || (size > 0 && (compressed == 0 || size as f64 / compressed as f64 > 100.0))
        {
            return Err(fault(
                "TOO_LARGE",
                "Package exceeds worker expansion limits.",
            ));
        }
        names.push(name);
    }
    Ok((names, expanded))
}
fn format_priority(name: &[u8]) -> usize {
    match name {
        b"word/document.xml" => 3,
        b"xl/workbook.xml" => 2,
        b"ppt/presentation.xml" => 1,
        _ => 0,
    }
}
fn format_name(priority: usize) -> &'static str {
    ["zip", "pptx", "xlsx", "docx"][priority]
}
fn scan_archive_format(
    z: &mut ZipIterable<io::Cursor<&[u8]>>,
    deadline: Option<Instant>,
) -> Result<&'static str> {
    let mut priority = 0;
    let count = z.len();
    let files = z
        .files()
        .map_err(|_| fault("MALFORMED", "Central Directory corrupt."))?;
    for _ in 0..count {
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(fault("TIMEOUT", "Operation timed out."));
        }
        let e = files
            .next()
            .ok_or(fault("MALFORMED", "Central Directory corrupt."))?
            .map_err(|_| fault("MALFORMED", "Central Directory corrupt."))?;
        priority = priority.max(format_priority(e.name_raw()));
    }
    Ok(format_name(priority))
}
fn detect(b: &[u8], deadline: Option<Instant>) -> Result<(String, Vec<String>, u64)> {
    if b.starts_with(b"%PDF-") {
        return Ok(("pdf".into(), vec![], 0));
    }
    if !b.starts_with(b"PK\x03\x04") {
        return Ok(("unknown".into(), vec![], 0));
    }
    let mut z = archive(b)?;
    let fmt = scan_archive_format(&mut z, deadline)?;
    if fmt == "zip" {
        return Ok((fmt.into(), vec![], 0));
    }
    let (validated, expanded) = validate_zip(&mut z, deadline)?;
    Ok((fmt.into(), validated, expanded))
}
fn parse_tsv(tsv: &str, deadline: Option<Instant>) -> Result<Value> {
    let mut regions = Vec::new();
    for line in tsv.split(['\r', '\n']) {
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(fault("TIMEOUT", "Operation timed out."));
        }
        if line.is_empty() || line.to_ascii_lowercase().starts_with("level\t") {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 12 || f[0].trim().parse::<i32>().ok() != Some(5) {
            continue;
        }
        let (Ok(page), Ok(left), Ok(top), Ok(width), Ok(height), Ok(conf)) = (
            f[1].trim().parse::<i32>(),
            f[6].trim().parse::<i32>(),
            f[7].trim().parse::<i32>(),
            f[8].trim().parse::<i32>(),
            f[9].trim().parse::<i32>(),
            f[10].trim().parse::<f64>(),
        ) else {
            continue;
        };
        if !conf.is_finite() || f[11].trim().is_empty() {
            continue;
        }
        regions.push(json!({"text":f[11],"page":page,"left":left,"top":top,"width":width,"height":height,"confidence":conf}));
    }
    let texts: Vec<&str> = regions.iter().filter_map(|r| r["text"].as_str()).collect();
    let joined = texts.join(" ");
    let avg = if regions.is_empty() {
        Value::Null
    } else {
        json!(
            regions
                .iter()
                .map(|r| r["confidence"].as_f64().unwrap())
                .sum::<f64>()
                / regions.len() as f64
        )
    };
    let mut v = json!({"text":joined,"regionCount":regions.len(),"regions":regions});
    if !avg.is_null() {
        v["averageConfidence"] = avg;
    }
    Ok(v)
}
fn handle(line: &str) -> Value {
    if line.encode_utf16().count() > MAX_REQUEST_UTF16 {
        return request_too_large();
    }
    let req = match Request::parse(line) {
        Ok(v) => v,
        Err(_) => {
            return response(
                "unknown",
                false,
                "INVALID_JSON",
                None,
                Some("Request is not valid JSON."),
            )
        }
    };
    let id = req.id.as_deref().unwrap_or_default();
    if id.trim().is_empty() {
        return response(
            req.id.as_deref().unwrap_or("unknown"),
            false,
            "INVALID_REQUEST",
            None,
            Some("Request id is required."),
        );
    }
    let cmd = req.command.as_deref().unwrap_or_default();
    if cmd.trim().is_empty() {
        return response(
            id,
            false,
            "INVALID_REQUEST",
            None,
            Some("Command is required."),
        );
    }
    let timeout = req
        .timeout_ms
        .map(|x| Duration::from_millis(x.clamp(1, 300_000) as u64));
    let deadline = timeout.and_then(|d| Instant::now().checked_add(d));
    let outcome = (|| -> Result<Value> {
        let c = cmd.trim().to_ascii_lowercase();
        match c.as_str() {
            "ping" => Ok(json!({"status":"ok","worker":"docredock-worker","protocol":1})),
            "probe" => {
                let b = read_path(req.path.as_deref(), deadline)?;
                let sha = hash(&b);
                if b.starts_with(b"%PDF-") {
                    return Ok(
                        json!({"format":"pdf","isSupported":true,"isZipPackage":false,"evidence":["pdf-magic"],"sizeBytes":b.len(),"sha256":sha}),
                    );
                }
                if !b.starts_with(b"PK\x03\x04") {
                    return Ok(
                        json!({"format":"unknown","isSupported":false,"isZipPackage":false,"evidence":["unsupported-magic"],"sizeBytes":b.len(),"sha256":sha}),
                    );
                }
                let mut z = archive(&b)?;
                let (names, _) = validate_zip(&mut z, deadline)?;
                let priority = names
                    .iter()
                    .map(|name| format_priority(name.as_bytes()))
                    .max()
                    .unwrap_or_default();
                let fmt = format_name(priority);
                let mut evidence = vec!["zip-magic"];
                if fmt != "zip" && fmt != "unknown" {
                    evidence.push("ooxml-required-part")
                }
                Ok(
                    json!({"format":if fmt=="zip"{"unknown"}else{fmt},"isSupported":fmt!="zip","isZipPackage":true,"evidence":evidence,"sizeBytes":b.len(),"sha256":sha}),
                )
            }
            "extract_metadata" | "metadata" => {
                let b = read_path(req.path.as_deref(), deadline)?;
                let (fmt, names, expanded) = detect(&b, deadline)?;
                let mut entries = Vec::new();
                let mut exp = 0u64;
                if ["docx", "xlsx", "pptx"].contains(&fmt.as_str()) {
                    entries = names;
                    exp = expanded;
                    entries.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
                }
                Ok(
                    json!({"format":fmt,"sizeBytes":b.len(),"sha256":hash(&b),"entryCount":entries.len(),"expandedBytes":exp,"entries":entries}),
                )
            }
            "parse_ocr_tsv" | "ocr_tsv" => {
                if let Some(tsv) = req.tsv.as_deref().filter(|value| !value.is_empty()) {
                    return parse_tsv(tsv, deadline);
                }
                let bytes = req
                    .path
                    .as_deref()
                    .map(|path| read_path(Some(path), deadline))
                    .transpose()?;
                let tsv = bytes
                    .as_deref()
                    .map(String::from_utf8_lossy)
                    .unwrap_or_default();
                if tsv.is_empty() {
                    return Err(fault(
                        "INVALID_REQUEST",
                        "TSV content or a local TSV path is required.",
                    ));
                }
                parse_tsv(&tsv, deadline)
            }
            _ => Err(fault("UNSUPPORTED_COMMAND", "Command is not supported.")),
        }
    })();
    match outcome {
        Ok(v) => response(id, true, "OK", Some(v), None),
        Err(e) => response(id, false, e.code, None, Some(e.message)),
    }
}
fn request_too_large() -> Value {
    response(
        "unknown",
        false,
        "TOO_LARGE",
        None,
        Some("Request exceeds the worker protocol limit."),
    )
}

fn main() {
    let stdin = io::stdin();
    let mut stdin = stdin.lock();
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    let mut line = Vec::new();
    let mut skip_lf = false;
    loop {
        let out = match input::read_line(&mut stdin, &mut line, &mut skip_lf, MAX_REQUEST_UTF16 * 3)
        {
            Ok(input::Line::Data) => {
                let decoded = String::from_utf8_lossy(&line);
                if decoded.trim().is_empty() {
                    continue;
                }
                handle(&decoded)
            }
            Ok(input::Line::Blank) => continue,
            Ok(input::Line::TooLarge) => request_too_large(),
            Ok(input::Line::End) | Err(_) => break,
        };
        if writeln!(stdout, "{}", out)
            .and_then(|_| stdout.flush())
            .is_err()
        {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, fs, io::Cursor, sync::Mutex};
    use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn fixture(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let mut seen = std::collections::HashSet::new();
        let mut replacements = Vec::new();
        for (name, content) in entries {
            let stored_name = if seen.insert(*name) {
                (*name).to_owned()
            } else {
                let mut alternate = name.as_bytes().to_vec();
                let offset = alternate.iter().position(u8::is_ascii_lowercase).unwrap();
                alternate[offset] = alternate[offset].to_ascii_uppercase();
                let alternate = String::from_utf8(alternate).unwrap();
                replacements.push((alternate.as_bytes().to_vec(), name.as_bytes().to_vec()));
                alternate
            };
            writer
                .start_file(
                    stored_name,
                    SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
                )
                .unwrap();
            io::Write::write_all(&mut writer, content).unwrap();
        }
        let mut bytes = writer.finish().unwrap().into_inner();
        for (from, to) in replacements {
            let mut start = 0;
            while let Some(offset) = bytes[start..].windows(from.len()).position(|w| w == from) {
                let index = start + offset;
                bytes[index..index + from.len()].copy_from_slice(&to);
                start = index + to.len();
            }
        }
        bytes
    }
    #[test]
    fn protocol_stable_errors_and_ping() {
        assert_eq!(handle("nope")["code"], "INVALID_JSON");
        assert_eq!(
            handle(r#"{"id":"x","command":"shell"}"#)["code"],
            "UNSUPPORTED_COMMAND"
        );
        assert_eq!(
            handle(r#"{"id":"x","command":"ping"}"#)["result"]["worker"],
            "docredock-worker"
        );
    }
    #[test]
    fn tsv_crlf_lf_cr_and_finite() {
        let v=parse_tsv("h\r\n5\t1\t1\t1\t1\t1\t10\t20\t30\t40\t96.5\tHello\r5\t1\t1\t1\t1\t1\t1\t2\t3\t4\tNaN\tNo",None).unwrap();
        assert_eq!(v["regionCount"], 1);
        assert_eq!(v["text"], "Hello");
        assert_eq!(v["averageConfidence"], 96.5);
    }
    #[test]
    fn absent_tsv_and_bad_types() {
        assert_eq!(handle(r#"{"id":"x","command":4}"#)["code"], "INVALID_JSON");
        assert_eq!(
            handle(r#"{"id":"x","command":"parse_ocr_tsv"}"#)["code"],
            "INVALID_REQUEST"
        );
    }
    #[test]
    fn file_hash_and_path_containment() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = env::temp_dir().join(format!("drmd-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&base);
        let p = base.join("x");
        fs::write(&p, b"%PDF-x").unwrap();
        let old = env::var_os("DRMD_WORKER_ROOT");
        env::set_var("DRMD_WORKER_ROOT", &base);
        let v = handle(
            &serde_json::to_string(&json!({"id":"x","command":"probe","path":p.to_string_lossy()}))
                .unwrap(),
        );
        assert_eq!(v["result"]["sha256"], hash(b"%PDF-x"));
        let out = base.with_file_name(format!("drmd-outside-{}", std::process::id()));
        fs::write(&out, b"x").unwrap();
        assert_eq!(
            checked_path(Some(out.to_str().unwrap())).unwrap_err().code,
            "PATH_INVALID"
        );
        let large = base.join("large");
        let lf = fs::File::create(&large).unwrap();
        lf.set_len(MAX_FILE + 1).unwrap();
        assert_eq!(
            checked_path(Some(large.to_str().unwrap()))
                .unwrap_err()
                .code,
            "TOO_LARGE"
        );
        match old {
            Some(x) => env::set_var("DRMD_WORKER_ROOT", x),
            None => env::remove_var("DRMD_WORKER_ROOT"),
        };
        let _ = fs::remove_file(out);
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn metadata_preserves_duplicate_names_then_utf16_sorts_and_prefers_docx() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = fixture(&[
            ("word/document.xml", b"a"),
            ("xl/workbook.xml", b"b"),
            ("ppt/presentation.xml", b"c"),
            ("word/document.xml", b"d"),
            ("\u{e000}.xml", b"e"),
            ("\u{10000}.xml", b"f"),
        ]);
        let dir = env::temp_dir().join(format!("drmd-zip-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("office.zip");
        fs::write(&path, &bytes).unwrap();
        let old = env::var_os("DRMD_WORKER_ROOT");
        env::set_var("DRMD_WORKER_ROOT", &dir);
        let req = json!({"id":"z","command":"metadata","path":path.to_string_lossy()});
        let out = handle(&req.to_string());
        assert_eq!(out["result"]["format"], "docx");
        assert_eq!(out["result"]["entryCount"], 6);
        assert_eq!(out["result"]["entries"][4], "\u{10000}.xml");
        assert_eq!(out["result"]["entries"][5], "\u{e000}.xml");
        assert_eq!(out["result"]["entries"][1], "word/document.xml");
        assert_eq!(out["result"]["entries"][2], "word/document.xml");
        match old {
            Some(v) => env::set_var("DRMD_WORKER_ROOT", v),
            None => env::remove_var("DRMD_WORKER_ROOT"),
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn unknown_zip_metadata_skips_probe_validation() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = fixture(&[("../unsafe", b"x")]);
        let dir = env::temp_dir().join(format!("drmd-unknown-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("unknown.zip");
        fs::write(&path, &bytes).unwrap();
        let old = env::var_os("DRMD_WORKER_ROOT");
        env::set_var("DRMD_WORKER_ROOT", &dir);
        let path = path.to_string_lossy();
        let probe = handle(&json!({"id":"p","command":"probe","path":path}).to_string());
        let metadata = handle(&json!({"id":"m","command":"metadata","path":path}).to_string());
        assert_eq!(probe["code"], "PATH_INVALID");
        assert_eq!(
            metadata["result"]["format"], "zip",
            "metadata response: {metadata}"
        );
        match old {
            Some(v) => env::set_var("DRMD_WORKER_ROOT", v),
            None => env::remove_var("DRMD_WORKER_ROOT"),
        }
        let _ = fs::remove_dir_all(dir);
    }
}
