// AI package verification, review, reading and search without .NET.
use crate::model::BoxError;
use serde::{Deserialize, Deserializer, de};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{Cursor, Read};
use std::path::Path;

const MAX_FILE_BYTES: u64 = 200 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
const MAX_ENTRIES: usize = 20_000;
const MAX_JSON_BYTES: u64 = 32 * 1024 * 1024;
const MAX_EXPANDED_LOCATIONS: usize = 8 * 1024 * 1024;
const MAX_MARKDOWN_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SEARCH_QUERY_CHARS: usize = 4096;
const MAX_SEARCH_LINE_BYTES: usize = 1024;
const MAX_SEARCH_LINES: usize = 200;

fn err<T>(message: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Result<T, BoxError> {
    Err(message.into())
}
fn text(v: &Value) -> Option<&str> {
    v.as_str()
}
fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push(char::from_digit((byte >> 4) as u32, 16).unwrap());
        out.push(char::from_digit((byte & 15) as u32, 16).unwrap());
    }
    out
}
fn is_sha(value: Option<&str>) -> bool {
    value.map_or(false, |s| {
        s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
    })
}
pub(crate) fn safe_package_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 2048
        && path.split('/').all(|part| {
            !part.is_empty()
                && part.len() <= 255
                && !part.ends_with(['.', ' '])
                && !part.chars().any(|ch| {
                    ch.is_control() || matches!(ch, '\\' | ':' | '"' | '<' | '>' | '?' | '*' | '|')
                })
        })
}

fn check_names<'a>(paths: impl Iterator<Item = &'a str>, what: &str) -> Result<(), BoxError> {
    let mut seen = HashSet::new();
    let mut lowered = HashSet::new();
    for path in paths {
        if !safe_package_path(path) {
            return err(format!("{what} has an unsafe path: '{path}'"));
        }
        if !seen.insert(path) {
            return err(format!("{what} list the path '{path}' twice"));
        }
        if !lowered.insert(path.to_lowercase()) {
            return err(format!(
                "{what} have paths that differ only in case near '{path}'"
            ));
        }
    }
    Ok(())
}
struct UniqueKeys;

impl<'de> Deserialize<'de> for UniqueKeys {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(Self)
    }
}

impl<'de> de::Visitor<'de> for UniqueKeys {
    type Value = Self;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("JSON with unique object keys")
    }

    fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self, A::Error> {
        let mut keys = HashSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !keys.insert(key.clone()) {
                return Err(de::Error::custom(format!("key '{key}' appears twice")));
            }
            map.next_value::<Self>()?;
        }
        Ok(Self)
    }

    fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self, A::Error> {
        while seq.next_element::<Self>()?.is_some() {}
        Ok(Self)
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self, E> {
        Ok(Self)
    }
    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self, E> {
        Ok(Self)
    }
    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self, E> {
        Ok(Self)
    }
    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self, E> {
        Ok(Self)
    }
    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self, E> {
        Ok(Self)
    }
    fn visit_str<E: de::Error>(self, _: &str) -> Result<Self, E> {
        Ok(Self)
    }
}
pub(crate) fn parse_json(bytes: &[u8], name: &str) -> Result<Value, BoxError> {
    if bytes.len() as u64 > MAX_JSON_BYTES {
        return err(format!("{name} exceeds the JSON size limit"));
    }
    serde_json::from_slice::<UniqueKeys>(bytes).map_err(|error| format!("{name}: {error}"))?;
    serde_json::from_slice(bytes)
        .map_err(|error| format!("{name}: is not valid JSON: {error}").into())
}
fn obj<'a>(value: &'a Value, where_: &str) -> Result<&'a Map<String, Value>, BoxError> {
    value
        .as_object()
        .ok_or_else(|| format!("{where_} is not a JSON object").into())
}
fn req<'a>(map: &'a Map<String, Value>, where_: &str, key: &str) -> Result<&'a Value, BoxError> {
    map.get(key)
        .ok_or_else(|| format!("{where_} has no {key}").into())
}
fn req_text<'a>(map: &'a Map<String, Value>, where_: &str, key: &str) -> Result<&'a str, BoxError> {
    text(req(map, where_, key)?).ok_or_else(|| format!("{where_}.{key} is not a string").into())
}
fn opt_text<'a>(
    map: &'a Map<String, Value>,
    where_: &str,
    key: &str,
) -> Result<Option<&'a str>, BoxError> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => text(value)
            .map(Some)
            .ok_or_else(|| format!("{where_}.{key} is not a string").into()),
    }
}
fn req_flag(map: &Map<String, Value>, where_: &str, key: &str) -> Result<bool, BoxError> {
    req(map, where_, key)?
        .as_bool()
        .ok_or_else(|| format!("{where_}.{key} is not a boolean").into())
}
fn opt_flag(map: &Map<String, Value>, where_: &str, key: &str) -> Result<Option<bool>, BoxError> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_bool()
            .map(Some)
            .ok_or_else(|| format!("{where_}.{key} must be true or false").into()),
    }
}
fn req_count(map: &Map<String, Value>, where_: &str, key: &str) -> Result<u64, BoxError> {
    req(map, where_, key)?
        .as_u64()
        .ok_or_else(|| format!("{where_}.{key} is not a non-negative integer").into())
}
fn opt_count(map: &Map<String, Value>, where_: &str, key: &str) -> Result<Option<u64>, BoxError> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("{where_}.{key} is not a non-negative integer").into()),
    }
}
fn req_array<'a>(
    map: &'a Map<String, Value>,
    where_: &str,
    key: &str,
) -> Result<&'a [Value], BoxError> {
    req(map, where_, key)?
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| format!("{where_}.{key} is not an array").into())
}
fn req_strings<'a>(
    map: &'a Map<String, Value>,
    where_: &str,
    key: &str,
) -> Result<Vec<&'a str>, BoxError> {
    req_array(map, where_, key)?
        .iter()
        .map(|item| text(item).ok_or_else(|| format!("{where_}.{key} holds a non-string").into()))
        .collect()
}
fn opt_strings<'a>(
    map: &'a Map<String, Value>,
    where_: &str,
    key: &str,
) -> Result<Option<Vec<&'a str>>, BoxError> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                text(item).ok_or_else(|| format!("{where_}.{key} holds a non-string").into())
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        Some(_) => err(format!("{where_}.{key} is not an array")),
    }
}

enum Package {
    Dir {
        root: std::path::PathBuf,
        files: Vec<String>,
    },
    Zip {
        archive: zip::ZipArchive<Cursor<Vec<u8>>>,
        names: Vec<String>,
        index_of: HashMap<String, usize>,
    },
}

impl Package {
    fn open(path: &Path) -> Result<Package, BoxError> {
        let meta = fs::symlink_metadata(path)
            .map_err(|e| format!("cannot open AI package {}: {e}", path.display()))?;
        if is_link(&meta) {
            return err("AI package path is a symlink; refusing".to_string());
        }
        if meta.is_dir() {
            let mut files = Vec::new();
            walk(path, Path::new(""), &mut files, &mut 0)?;
            check_names(files.iter().map(String::as_str), "AI package files")?;
            files.sort();
            return Ok(Package::Dir {
                root: path.to_path_buf(),
                files,
            });
        }
        if !meta.is_file() {
            return err("AI package is neither a folder nor a file".to_string());
        }
        if meta.len() > MAX_FILE_BYTES {
            return err("AI package ZIP exceeds 200 MiB".to_string());
        }
        let bytes = read_regular_file(path, MAX_FILE_BYTES)?;
        let count =
            zip::unstable::read::ZipIterable::try_new(Cursor::new(&bytes), Default::default())?
                .len();
        if count > MAX_ENTRIES {
            return err("the ZIP archive holds too many entries");
        }
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
            .map_err(|e| format!("not a package folder or ZIP archive: {e}"))?;
        if archive.len() != count {
            return err("the ZIP archive has duplicate entries");
        }
        let mut names = Vec::new();
        let mut index_of: HashMap<String, usize> = HashMap::new();
        let mut folded = HashSet::new();
        for index in 0..archive.len() {
            let entry = archive
                .by_index(index)
                .map_err(|e| format!("cannot read ZIP entry {index}: {e}"))?;
            let name = entry
                .name()
                .map_err(|e| format!("cannot read ZIP entry {index}: {e}"))?
                .to_string();
            let name = if entry.is_dir() {
                name.strip_suffix('/').unwrap_or(&name)
            } else {
                &name
            };
            if !safe_package_path(name) {
                return err(format!("ZIP entry name is unsafe: '{name}'"));
            }
            if entry.is_symlink() {
                return err(format!("ZIP entry is a symlink: '{name}'"));
            }
            if !folded.insert(name.to_lowercase()) {
                return err(format!("the ZIP holds the entry '{name}' more than once"));
            }
            if !entry.is_dir() {
                names.push(name.to_owned());
                index_of.insert(name.to_owned(), index);
            }
        }
        Ok(Package::Zip {
            archive,
            names,
            index_of,
        })
    }
    fn list(&self) -> &[String] {
        match self {
            Package::Dir { files, .. } => files,
            Package::Zip { names, .. } => names,
        }
    }
    fn has(&self, name: &str) -> bool {
        self.list().iter().any(|n| n == name)
    }
    fn content(&mut self, name: &str, limit: u64) -> Result<Vec<u8>, BoxError> {
        if !safe_package_path(name) {
            return err("Invalid package entry path");
        }
        let limit = limit.min(MAX_FILE_BYTES);
        match self {
            Package::Dir { root, .. } => {
                let mut item = root.clone();
                let mut components = name.split('/').peekable();
                while let Some(component) = components.next() {
                    item.push(component);
                    if components.peek().is_some() {
                        let meta = fs::symlink_metadata(&item)?;
                        if is_link(&meta) || !meta.is_dir() {
                            return err(format!("'{name}' passes through an unsafe directory"));
                        }
                    }
                }
                read_regular_file(&item, limit)
            }
            Package::Zip {
                archive, index_of, ..
            } => {
                let index = *index_of
                    .get(name)
                    .ok_or_else(|| format!("'{name}' is missing from the package"))?;
                let mut entry = archive
                    .by_index(index)
                    .map_err(|e| format!("cannot open '{name}': {e}"))?;
                if entry.encrypted() {
                    return err(format!("'{name}' is encrypted"));
                }
                if entry.size() > limit {
                    return err(format!("'{name}' exceeds the size limit"));
                }
                let mut bytes = Vec::new();
                entry
                    .by_ref()
                    .take(limit + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|e| format!("cannot read '{name}': {e}"))?;
                if bytes.len() as u64 > limit {
                    return err(format!("'{name}' expands past the size limit"));
                }
                Ok(bytes)
            }
        }
    }
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}

fn read_regular_file(path: &Path, limit: u64) -> Result<Vec<u8>, BoxError> {
    let meta = fs::symlink_metadata(path)?;
    if is_link(&meta) || !meta.is_file() || meta.len() > limit {
        return err(format!(
            "'{}' is not a regular file within the size limit",
            path.display()
        ));
    }
    let file = fs::File::open(path)?;
    if !file.metadata()?.is_file() {
        return err(format!("'{}' is not a regular file", path.display()));
    }
    let mut data = Vec::new();
    file.take(limit + 1).read_to_end(&mut data)?;
    if data.len() as u64 > limit {
        return err(format!("'{}' exceeds the size limit", path.display()));
    }
    Ok(data)
}

fn walk(
    root: &Path,
    relative: &Path,
    files: &mut Vec<String>,
    count: &mut usize,
) -> Result<(), BoxError> {
    if relative.components().count() > 64 {
        return err("AI package directories are nested too deeply");
    }
    let dir = root.join(relative);
    for item in fs::read_dir(&dir)? {
        let item = item?;
        *count += 1;
        if *count > MAX_ENTRIES {
            return err("AI package folder holds too many entries");
        }
        let name = item
            .file_name()
            .into_string()
            .map_err(|_| "invalid Unicode package entry name")?;
        let path = relative.join(&name);
        let meta = fs::symlink_metadata(item.path())?;
        if is_link(&meta) {
            return err(format!(
                "the package holds a symlink: '{}'",
                path.to_string_lossy()
            ));
        }
        if meta.is_dir() {
            walk(root, &path, files, count)?;
        } else if meta.is_file() {
            files.push(path.to_string_lossy().replace('\\', "/"));
        } else {
            return err(format!(
                "the package holds a non-regular file: '{}'",
                path.to_string_lossy()
            ));
        }
    }
    Ok(())
}

struct Manifest {
    identity: String,
    schema: String,
    source_file: String,
    content_policy: String,
    token_estimate_multiplier: Option<f64>,
    review: String,
    report: String,
    source_index: Option<String>,
    parts: Vec<Value>,
    files: Vec<(String, u64, String)>,
}

fn location_json(map: &Map<String, Value>, where_: &str, id: String) -> Result<Value, BoxError> {
    Ok(json!({
        "id": id,
        "partition_id": req_text(map, where_, "partition_id")?,
        "label": req_text(map, where_, "label")?,
        "page_number": opt_count(map, where_, "page_number")?,
        "slide_number": opt_count(map, where_, "slide_number")?,
        "sheet_name": opt_text(map, where_, "sheet_name")?,
        "heading_path": opt_strings(map, where_, "heading_path")?,
    }))
}

fn table_block(part: &Map<String, Value>, where_: &str) -> Result<Option<Value>, BoxError> {
    let Some(raw) = part.get("table_block").filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let where_ = format!("{where_}.table_block");
    let block = obj(raw, &where_)?;
    let index = req_count(block, &where_, "index")?;
    let count = req_count(block, &where_, "count")?;
    if !(1..=count).contains(&index) {
        return err(format!(
            "{where_}.index must be from 1 to count ({count}), got {index}"
        ));
    }
    Ok(Some(json!({
        "table_id": req_text(block, &where_, "table_id")?,
        "index": index,
        "count": count,
        "row_range": req_text(block, &where_, "row_range")?,
        "header_range": opt_text(block, &where_, "header_range")?,
        "context_range": opt_text(block, &where_, "context_range")?,
        "previous_part": opt_text(block, &where_, "previous_part")?,
        "next_part": opt_text(block, &where_, "next_part")?,
    })))
}

fn check_table_blocks(parts: &[Value], part_ids: &HashSet<&str>) -> Result<(), BoxError> {
    let mut tables = BTreeMap::<&str, Vec<(&str, &Value)>>::new();
    for part in parts {
        let Some(block) = part.get("table_block").filter(|value| !value.is_null()) else {
            continue;
        };
        let id = part["id"].as_str().unwrap_or_default();
        for key in ["previous_part", "next_part"] {
            if let Some(neighbor) = block[key]
                .as_str()
                .filter(|value| !part_ids.contains(value))
            {
                return err(format!(
                    "part {id} table_block.{key} names an unknown part '{neighbor}'"
                ));
            }
        }
        let table = block["table_id"].as_str().unwrap_or_default();
        tables.entry(table).or_default().push((id, block));
    }
    for (table, mut blocks) in tables {
        blocks.sort_unstable_by_key(|(_, block)| block["index"].as_u64().unwrap_or_default());
        for (position, (id, block)) in blocks.iter().enumerate() {
            if block["count"].as_u64() != Some(blocks.len() as u64) {
                return err(format!(
                    "part {id} table_block.count does not match table '{table}'"
                ));
            }
            if block["index"].as_u64() != Some((position + 1) as u64) {
                return err(format!(
                    "table '{table}' must have exactly one block at every table_block.index"
                ));
            }
        }
        for (position, (id, block)) in blocks.iter().enumerate() {
            let previous = position.checked_sub(1).map(|i| blocks[i].0);
            let next = blocks.get(position + 1).map(|(id, _)| *id);
            for (key, expected) in [("previous_part", previous), ("next_part", next)] {
                if block[key].as_str() != expected {
                    return err(format!(
                        "part {id} table_block.{key} does not match table '{table}'"
                    ));
                }
            }
        }
    }
    Ok(())
}

fn parse_manifest(bytes: &[u8]) -> Result<Manifest, BoxError> {
    let root = parse_json(bytes, "manifest.json")?;
    let root = obj(&root, "manifest.json")?;
    let version = text(req(root, "manifest.json", "schema_version")?)
        .ok_or("manifest.json schema_version is not a string")?;
    if !(version.starts_with("1.") || version.starts_with("2.")) {
        return err(format!(
            "unsupported AI package manifest schema_version '{version}' (supported: 1.x, 2.x)"
        ));
    }
    let legacy = version.starts_with("1.");
    let source = obj(req(root, "manifest.json", "source")?, "source")?;
    let source_file = req_text(source, "source", "file_name")?.to_string();
    if !is_sha(source.get("sha256").and_then(text)) {
        return err("source.sha256 is not a 64-digit hex SHA-256".to_string());
    }
    let _ = req_text(source, "source", "format")?;
    let content_policy = req_text(root, "manifest.json", "content_policy")?.to_string();
    let token_estimate_multiplier = match root.get("token_estimate_multiplier") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_f64()
                .filter(|&value| crate::ai_package::supports_token_estimate_multiplier(value))
                .ok_or("token_estimate_multiplier must be a finite number from 1 to 100")?,
        ),
    };
    let declared_files = req_array(root, "manifest.json", "files")?;
    let declared_parts = req_array(root, "manifest.json", "parts")?;
    if declared_files.len() > MAX_ENTRIES || declared_parts.len() > MAX_ENTRIES {
        return err("The manifest exceeds the file or part count limit");
    }
    let mut files = Vec::new();
    for (position, item) in declared_files.iter().enumerate() {
        let where_ = format!("files[{position}]");
        let entry = obj(item, &where_)?;
        let path = req_text(entry, &where_, "path")?.to_string();
        if path == "manifest.json" {
            return err(format!(
                "{where_}.path is manifest.json, which cannot hold its own hash"
            ));
        }
        let sha = text(req(entry, &where_, "sha256")?)
            .unwrap_or_default()
            .to_string();
        if !is_sha(Some(&sha)) {
            return err(format!("{where_}.sha256 is not a 64-digit hex SHA-256"));
        }
        let bytes_count = req_count(entry, &where_, "bytes")?;
        files.push((path, bytes_count, sha));
    }
    check_names(files.iter().map(|f| f.0.as_str()), "files")?;
    let listed: HashSet<&str> = files.iter().map(|f| f.0.as_str()).collect();
    let mut parts: Vec<Value> = Vec::new();
    if legacy {
        let mut keys: HashMap<String, usize> = HashMap::new();
        for (position, part) in declared_parts.iter().enumerate() {
            let where_ = format!("parts[{position}]");
            let map = obj(part, &where_)?;
            let node_ids = req_strings(map, &where_, "node_ids")?;
            let sources = req_array(map, &where_, "sources")?;
            if sources.len() != node_ids.len() {
                return err(format!(
                    "{where_} lists {} node_ids but {} sources; schema 1.x pairs them one to one",
                    node_ids.len(),
                    sources.len()
                ));
            }
            let mut part_nodes: Vec<(String, String, Option<String>)> = Vec::new();
            for (index, source) in sources.iter().enumerate() {
                let source_where = format!("{where_}.sources[{index}]");
                let smap = obj(source, &source_where)?;
                let location = location_json(smap, &source_where, String::new())?;
                let key = serde_json::to_string(&location)?;
                let next = keys.len();
                let id = keys.entry(key.clone()).or_insert(next).clone();
                let id = format!("source-{:04}", id + 1);
                part_nodes.push((
                    id,
                    node_ids[index].to_string(),
                    opt_text(smap, &source_where, "cell_address")?.map(str::to_string),
                ));
            }
            parts.push(json!({
                "id": req_text(map, &where_, "id")?,
                "path": req_text(map, &where_, "path")?,
                "estimated_tokens": Value::Null,
                "source_ids": part_nodes.iter().map(|n| n.0.clone()).collect::<Vec<_>>(),
                "nodes": part_nodes,
                "locations": Vec::<Value>::new(),
            }));
        }
    } else {
        let mut by_id = HashMap::new();
        for (position, item) in req_array(root, "manifest.json", "locations")?
            .iter()
            .enumerate()
        {
            let where_ = format!("locations[{position}]");
            let map = obj(item, &where_)?;
            let id = req_text(map, &where_, "id")?.to_string();
            let location = location_json(map, &where_, id.clone())?;
            let size = serde_json::to_vec(&location)?.len();
            if by_id.insert(id.clone(), (location, size)).is_some() {
                return err(format!("locations list '{id}' twice"));
            }
        }
        let mut remaining = MAX_EXPANDED_LOCATIONS;
        for (position, part) in declared_parts.iter().enumerate() {
            let where_ = format!("parts[{position}]");
            let map = obj(part, &where_)?;
            let id = req_text(map, &where_, "id")?.to_string();
            let source_ids = req_strings(map, &where_, "source_ids")?;
            let mut part_locations = Vec::new();
            for source_id in &source_ids {
                let (location, size) = by_id
                    .get(*source_id)
                    .ok_or_else(|| format!("part {id} names an unknown location '{source_id}'"))?;
                remaining = remaining
                    .checked_sub(*size)
                    .ok_or("Expanded package locations exceed the metadata limit")?;
                part_locations.push(location.clone());
            }
            let estimated_tokens = opt_count(map, &where_, "estimated_tokens")?;
            if estimated_tokens.is_some_and(|count| count > i32::MAX as u64) {
                return err(format!(
                    "{where_}.estimated_tokens exceeds the supported range"
                ));
            }
            parts.push(json!({
                "id": id,
                "path": req_text(map, &where_, "path")?,
                "node_count": req_count(map, &where_, "node_count")?,
                "estimated_tokens": estimated_tokens,
                "table_block": table_block(map, &where_)?,
                "source_ids": source_ids,
                "nodes": Vec::<Value>::new(),
                "locations": part_locations,
            }));
        }
    }
    let mut ids = HashSet::new();
    let mut paths = Vec::new();
    for part in &parts {
        let id = part["id"].as_str().unwrap_or_default();
        if !ids.insert(id) {
            return err(format!("parts list the id '{id}' twice"));
        }
        paths.push(part["path"].as_str().unwrap_or_default().to_string());
    }
    check_table_blocks(&parts, &ids)?;
    let document = opt_text(root, "manifest.json", "document")?
        .unwrap_or("document.md")
        .to_string();
    let review = opt_text(root, "manifest.json", "review")?
        .unwrap_or("review.md")
        .to_string();
    let report = opt_text(root, "manifest.json", "report")?
        .unwrap_or("report.json")
        .to_string();
    let source_index = opt_text(root, "manifest.json", "source_index")?.map(str::to_string);
    if !legacy && source_index.is_none() {
        return err("manifest.json has no source_index".to_string());
    }
    let roles = [document.as_str(), review.as_str(), report.as_str()]
        .into_iter()
        .chain(source_index.iter().map(String::as_str))
        .chain(paths.iter().map(String::as_str));
    check_names(roles, "Package file roles")?;
    let mut unlisted = Vec::new();
    for path in [document.as_str(), review.as_str(), report.as_str()]
        .into_iter()
        .chain(source_index.iter().map(String::as_str))
        .chain(parts.iter().map(|p| p["path"].as_str().unwrap_or_default()))
    {
        if !listed.contains(path) {
            unlisted.push(path);
        }
    }
    if !unlisted.is_empty() {
        return err(format!(
            "files does not list {}, so its size and SHA-256 cannot be checked",
            unlisted.join(", ")
        ));
    }
    Ok(Manifest {
        identity: sha256_hex(bytes),
        schema: version.to_string(),
        source_file,
        content_policy,
        token_estimate_multiplier,
        review,
        report,
        source_index,
        parts,
        files,
    })
}

fn check_nodes(
    groups: &[(&str, Vec<&str>, Vec<Option<&str>>)],
    part_id: &str,
    places: &mut HashMap<String, (String, String, Option<String>)>,
) -> Result<(), BoxError> {
    let mut listed = HashSet::new();
    for (source_id, node_ids, cells) in groups {
        for (index, node) in node_ids.iter().enumerate() {
            let cell = cells.get(index).copied().flatten();
            if !listed.insert(*node) {
                return err(format!("part {part_id} lists node '{node}' twice"));
            }
            let place = (
                part_id.to_string(),
                source_id.to_string(),
                cell.map(str::to_string),
            );
            if let Some(first) = places.get(*node) {
                if first.1 != place.1 || first.2 != place.2 {
                    return err(format!(
                        "part {part_id} puts node '{node}' at {}/{cell:?}, but part {} puts it at {}/{}",
                        place.1,
                        first.0,
                        first.1,
                        first.2.as_deref().unwrap_or("none")
                    ));
                }
            } else {
                places.insert((*node).to_string(), place);
            }
        }
    }
    Ok(())
}

fn source_groups(manifest: &Manifest, index: Option<&[u8]>) -> Result<Vec<Value>, BoxError> {
    let mut places: HashMap<String, (String, String, Option<String>)> = HashMap::new();
    let mut result = Vec::new();
    if let Some(name) = &manifest.source_index {
        let root = parse_json(index.ok_or_else(|| format!("'{name}' is missing"))?, name)?;
        let root = obj(&root, name)?;
        let version = req_text(root, name, "schema_version")?;
        if !version.starts_with("1.") {
            return err(format!(
                "{name} schema_version '{version}' is unsupported (supported: 1.x)"
            ));
        }
        let by_part: HashMap<&str, &Value> = manifest
            .parts
            .iter()
            .map(|p| (p["id"].as_str().unwrap_or_default(), p))
            .collect();
        let mut seen = HashSet::new();
        for (position, item) in req_array(root, name, "parts")?.iter().enumerate() {
            let where_ = format!("parts[{position}]");
            let map = obj(item, &where_)?;
            let id = req_text(map, &where_, "id")?;
            let part = by_part.get(id).ok_or_else(|| {
                format!("{where_} names a part the manifest does not list: '{id}'")
            })?;
            if !seen.insert(id) {
                return err(format!("{name} lists part '{id}' twice"));
            }
            let mut groups: Vec<(&str, Vec<&str>, Vec<Option<&str>>)> = Vec::new();
            for (group_position, group) in req_array(map, &where_, "sources")?.iter().enumerate() {
                let group_where = format!("{where_}.sources[{group_position}]");
                let gmap = obj(group, &group_where)?;
                let node_ids = req_strings(gmap, &group_where, "node_ids")?;
                let mut cells: Vec<Option<&str>> = Vec::new();
                match gmap.get("cell_addresses") {
                    None | Some(Value::Null) => {}
                    Some(Value::Array(items)) => {
                        if items.len() != node_ids.len() {
                            return err(format!(
                                "{}.cell_addresses must hold one address or null for each of its {} node_ids",
                                group_where,
                                node_ids.len()
                            ));
                        }
                        for item in items {
                            cells.push(match item {
                                Value::Null => None,
                                Value::String(s) => Some(s.as_str()),
                                _ => {
                                    return err(format!(
                                        "{}.cell_addresses holds a value that is not an address or null",
                                        group_where
                                    ))
                                }
                            });
                        }
                    }
                    Some(_) => {
                        return err(format!("{}.cell_addresses is not an array", group_where));
                    }
                }
                groups.push((req_text(gmap, &group_where, "source_id")?, node_ids, cells));
            }
            let expected: Vec<&str> = part["source_ids"]
                .as_array()
                .map(|a| a.iter().map(|v| v.as_str().unwrap_or_default()).collect())
                .unwrap_or_default();
            let named: Vec<&str> = groups.iter().map(|g| g.0).collect();
            if named.iter().collect::<HashSet<_>>().len() != named.len()
                || named.iter().collect::<HashSet<_>>() != expected.iter().collect::<HashSet<_>>()
            {
                return err(format!(
                    "{where_} groups name {named:?}, but the manifest part lists {expected:?}"
                ));
            }
            let total: usize = groups.iter().map(|g| g.1.len()).sum();
            if total != part["node_count"].as_u64().unwrap_or(0) as usize {
                return err(format!(
                    "{where_} lists {total} node ids, but the manifest part counts {}",
                    part["node_count"]
                ));
            }
            check_nodes(&groups, id, &mut places)?;
            result.push(
                json!({"id": id, "groups": groups.iter().map(|(source_id, node_ids, cells)| json!({
                "source_id": source_id,
                "node_ids": node_ids,
                "cell_addresses": cells,
            })).collect::<Vec<_>>() }),
            );
        }
        let absent: Vec<&str> = manifest
            .parts
            .iter()
            .map(|p| p["id"].as_str().unwrap_or_default())
            .filter(|id| !seen.contains(id))
            .collect();
        if !absent.is_empty() {
            return err(format!("{name} has no entry for {}", absent.join(", ")));
        }
        return Ok(result);
    }
    if !manifest.schema.starts_with("1.") {
        return err("AI package manifest has no source_index".to_string());
    }
    for part in &manifest.parts {
        let id = part["id"].as_str().unwrap_or_default();
        let nodes = part["nodes"].as_array().cloned().unwrap_or_default();
        let mut order: Vec<&str> = Vec::new();
        for node in &nodes {
            let source_id = node[0].as_str().unwrap_or_default();
            if !order.contains(&source_id) {
                order.push(source_id);
            }
        }
        let groups: Vec<(&str, Vec<&str>, Vec<Option<&str>>)> = order
            .iter()
            .map(|source_id| {
                let rows: Vec<&Vec<Value>> = nodes
                    .iter()
                    .map(|n| n.as_array().unwrap())
                    .filter(|n| n[0].as_str() == Some(source_id))
                    .collect();
                (
                    *source_id,
                    rows.iter()
                        .map(|n| n[1].as_str().unwrap_or_default())
                        .collect(),
                    rows.iter()
                        .map(|n| n[2].as_str())
                        .collect::<Vec<Option<&str>>>(),
                )
            })
            .collect();
        check_nodes(&groups, id, &mut places)?;
        result.push(
            json!({"id": id, "groups": groups.iter().map(|(source_id, node_ids, cells)| json!({
            "source_id": source_id,
            "node_ids": node_ids,
            "cell_addresses": cells,
        })).collect::<Vec<_>>() }),
        );
    }
    Ok(result)
}

struct Review {
    required: bool,
    conversion: bool,
    revision_sharing: bool,
    hidden_included: Option<bool>,
}

impl Review {
    fn hidden_review_required(&self, content_policy: &str) -> bool {
        self.hidden_included == Some(true)
            || self.hidden_included.is_none() && content_policy == "complete"
    }

    fn stop_reasons(&self, content_policy: &str, require_hidden_review: bool) -> Vec<&'static str> {
        let mut reasons = Vec::new();
        if self.conversion || self.required && !self.revision_sharing {
            reasons.push("conversion_review");
        }
        if self.revision_sharing {
            reasons.push("revision_sharing");
        }
        if require_hidden_review && self.hidden_review_required(content_policy) {
            reasons.push("hidden_content");
        }
        reasons
    }
}

fn parse_review(bytes: &[u8], name: &str) -> Result<Review, BoxError> {
    let root = parse_json(bytes, name)?;
    let root = obj(&root, name)?;
    let version = req_text(root, name, "schema_version")?;
    if !version.starts_with("1.") {
        return err(format!(
            "{name} schema_version '{version}' is unsupported (supported: 1.x)"
        ));
    }
    let review = obj(req(root, "review", "review")?, "review")?;
    let required = req_flag(review, "review", "required")?;
    let mut sharing_required = false;
    if let Some(raw) = root.get("sharing_review").filter(|value| !value.is_null()) {
        let sharing = obj(raw, "sharing_review")?;
        for key in [
            "required",
            "revisions_present",
            "revisions_included",
            "deleted_text_included",
        ] {
            req_flag(sharing, "sharing_review", key)?;
        }
        let policy = req_text(sharing, "sharing_review", "revisions_policy")?;
        if !matches!(policy, "final" | "markup" | "reject") {
            return err(format!(
                "sharing_review.revisions_policy must be final, markup or reject, got '{policy}'"
            ));
        }
        sharing_required = ["required", "revisions_included", "deleted_text_included"]
            .into_iter()
            .any(|key| sharing[key] == true);
    } else if let Some(diagnostics) = root.get("diagnostics").and_then(Value::as_array) {
        sharing_required = diagnostics.iter().any(|item| {
            item.get("code")
                .and_then(Value::as_str)
                .map_or(false, |code| code == "TrackedRevisionsPresent")
        });
    }
    let summary = match root.get("summary") {
        None | Some(Value::Null) => None,
        Some(value) => Some(obj(value, "summary")?),
    };
    let detected = match &summary {
        Some(flags) => opt_flag(flags, "summary", "review_items_detected")?,
        None => None,
    };
    let hidden = match &summary {
        Some(flags) => opt_flag(flags, "summary", "hidden_content_included")?,
        None => None,
    };
    Ok(Review {
        required: required || sharing_required,
        conversion: detected == Some(true)
            || required && (detected != Some(false) || !sharing_required),
        revision_sharing: sharing_required,
        hidden_included: hidden,
    })
}

fn affected_parts(manifest: &Manifest, report: &Value) -> Vec<String> {
    let mut partitions: Vec<&str> = Vec::new();
    for key in ["pages", "table_boundaries"] {
        if let Some(items) = report
            .get("review")
            .and_then(|r| r.get(key))
            .and_then(Value::as_array)
        {
            for item in items {
                if let Some(partition) = item.get("partition_id").and_then(Value::as_str) {
                    if !partitions.contains(&partition) {
                        partitions.push(partition);
                    }
                }
            }
        }
    }
    if partitions.is_empty() {
        return manifest
            .parts
            .iter()
            .filter_map(|part| part["id"].as_str().map(str::to_owned))
            .collect();
    }
    manifest
        .parts
        .iter()
        .filter(|part| {
            part["locations"]
                .as_array()
                .map(|locations| {
                    locations.iter().any(|location| {
                        location["partition_id"]
                            .as_str()
                            .map_or(false, |partition| partitions.contains(&partition))
                    })
                })
                .unwrap_or(false)
        })
        .map(|part| part["id"].as_str().unwrap_or_default().to_string())
        .collect()
}

fn open(path: &Path) -> Result<(Package, Manifest), BoxError> {
    let mut package = Package::open(path)?;
    if !package.has("manifest.json") {
        let nested = package
            .list()
            .iter()
            .find(|name| name.ends_with("/manifest.json"))
            .map(|name| name.as_str())
            .unwrap_or("no manifest.json anywhere");
        return err(format!(
            "AI package has no manifest.json at its top level; found '{nested}'; package files must be at the top level"
        ));
    }
    let manifest_bytes = package.content("manifest.json", MAX_JSON_BYTES)?;
    if manifest_bytes.len() as u64 > MAX_JSON_BYTES {
        return err("manifest.json exceeds 32 MiB".to_string());
    }
    let manifest = parse_manifest(&manifest_bytes)?;
    Ok((package, manifest))
}

fn verify(
    package: &mut Package,
    manifest: &Manifest,
    retained: &mut HashMap<String, Vec<u8>>,
) -> Result<(), BoxError> {
    let mut problems = Vec::new();
    let mut total: u64 = 0;
    for (path, expected_bytes, expected_sha) in &manifest.files {
        total = total.saturating_add(*expected_bytes);
        if total > MAX_TOTAL_BYTES {
            return err("the package expands past 512 MiB".to_string());
        }
        let actual = match package.content(path, *expected_bytes) {
            Ok(bytes) => bytes,
            Err(missing) => {
                problems.push(format!("{path}: missing ({missing})"));
                continue;
            }
        };
        if actual.len() as u64 != *expected_bytes {
            problems.push(format!(
                "{path}: size mismatch (expected {expected_bytes} bytes, got {})",
                actual.len()
            ));
        } else {
            let actual_sha = sha256_hex(&actual);
            if actual_sha != expected_sha.to_lowercase() {
                problems.push(format!(
                    "{path}: sha256 mismatch (expected {}, got {actual_sha})",
                    expected_sha.to_lowercase()
                ));
            } else if path == &manifest.report
                || path == &manifest.review
                || Some(path) == manifest.source_index.as_ref()
            {
                retained.insert(path.clone(), actual);
            }
        }
    }
    let listed: HashSet<&str> = manifest.files.iter().map(|f| f.0.as_str()).collect();
    for name in package.list() {
        let base = name.rsplit('/').next().unwrap_or(name);
        let system_left = matches!(base, ".DS_Store" | "Thumbs.db" | "desktop.ini")
            || base.starts_with("._")
            || name.split('/').next() == Some("__MACOSX");
        if name != "manifest.json" && !listed.contains(name.as_str()) && !system_left {
            problems.push(format!("{name}: not listed in the manifest"));
        }
    }
    if !problems.is_empty() {
        return err(format!(
            "AI package verification failed: {}",
            problems.join("; ")
        ));
    }
    Ok(())
}

fn verified_markdown(
    package: &mut Package,
    manifest: &Manifest,
    path: &str,
) -> Result<String, BoxError> {
    let (_, length, expected) = manifest
        .files
        .iter()
        .find(|(name, _, _)| name == path)
        .ok_or_else(|| format!("'{path}' is not listed in the manifest"))?;
    if *length > MAX_MARKDOWN_BYTES {
        return err("The part exceeds 64 MiB");
    }
    let bytes = package.content(path, *length)?;
    if bytes.len() as u64 != *length || !sha256_hex(&bytes).eq_ignore_ascii_case(expected) {
        return err(format!("'{path}' changed after verification"));
    }
    String::from_utf8(bytes).map_err(|_| format!("'{path}' is not UTF-8").into())
}

fn gate(reasons: &[&str]) -> Value {
    json!({
        "status": "review-required",
        "review_required": true,
        "stop_reasons": reasons,
        "next_action": "package_review",
    })
}

fn sources_json(part: &Value, groups: &Value, detail: &str) -> Value {
    let locations = part["locations"].as_array().cloned().unwrap_or_default();
    match detail {
        "compact" => Value::Array(
            locations
                .iter()
                .map(|location| {
                    json!({
                        "id": location["id"],
                        "label": location["label"],
                        "page_number": location["page_number"],
                        "slide_number": location["slide_number"],
                        "sheet_name": location["sheet_name"],
                    })
                })
                .collect(),
        ),
        _ => Value::Array(
            locations
                .iter()
                .map(|location| {
                    let id = location["id"].as_str().unwrap_or_default();
                    let part_id = part["id"].as_str().unwrap_or_default();
                    let part_groups = groups
                        .as_array()
                        .and_then(|all| {
                            all.iter()
                                .find(|entry| entry["id"].as_str() == Some(part_id))
                                .and_then(|entry| entry["groups"].as_array())
                        })
                        .map(|all| {
                            all.iter()
                                .filter(|group| group["source_id"].as_str() == Some(id))
                                .cloned()
                                .collect::<Vec<_>>()
                        });
                    json!({"location": location, "sources": part_groups})
                })
                .collect(),
        ),
    }
}

fn compact_source_ranges(part: &Value, groups: &[Value]) -> Vec<Value> {
    use crate::office::{MAX_SHEET_COLS, MAX_SHEET_ROWS, cell_address, cell_ref};

    let locations = part["locations"].as_array().map_or(&[][..], Vec::as_slice);
    if let Some(range) = part["table_block"]["row_range"].as_str() {
        return locations
            .iter()
            .find_map(|location| location["sheet_name"].as_str())
            .map(|sheet| json!({"sheet_name": sheet, "range": range, "kind": "table_block"}))
            .into_iter()
            .collect();
    }
    let sheets: HashMap<_, _> = locations
        .iter()
        .filter_map(|location| Some((location["id"].as_str()?, location["sheet_name"].as_str()?)))
        .collect();
    let mut coverage = BTreeMap::<&str, (usize, usize, usize, usize)>::new();
    let part_groups = groups
        .iter()
        .find(|entry| entry["id"] == part["id"])
        .and_then(|entry| entry["groups"].as_array())
        .into_iter()
        .flatten();
    for group in part_groups {
        let Some(sheet) = group["source_id"].as_str().and_then(|id| sheets.get(id)) else {
            continue;
        };
        for (row, column) in group["cell_addresses"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|value| value.as_str())
            .filter_map(cell_ref)
            .filter(|&(row, column)| row < MAX_SHEET_ROWS && column < MAX_SHEET_COLS)
        {
            let bounds = coverage.entry(sheet).or_insert((row, column, row, column));
            bounds.0 = bounds.0.min(row);
            bounds.1 = bounds.1.min(column);
            bounds.2 = bounds.2.max(row);
            bounds.3 = bounds.3.max(column);
        }
    }
    coverage
        .into_iter()
        .map(|(sheet, (first_row, first_column, last_row, last_column))| {
            let range = format!(
                "{}:{}",
                cell_address(first_row, first_column),
                cell_address(last_row, last_column),
            );
            json!({"sheet_name": sheet, "range": range, "kind": "coverage"})
        })
        .collect()
}

/// Verifies an AI package (folder or ZIP) and returns its review state with review.md.
pub fn review(path: &Path) -> Result<Value, BoxError> {
    review_with_identity(path).map(|(report, _)| report)
}

pub fn review_with_hidden_review(
    path: &Path,
    require_hidden_review: bool,
) -> Result<Value, BoxError> {
    review_impl(path, require_hidden_review).map(|(report, _)| report)
}

/// Returns the report and the identity of the exact manifest whose files were verified.
pub fn review_with_identity(path: &Path) -> Result<(Value, String), BoxError> {
    review_impl(path, true)
}

fn review_impl(path: &Path, require_hidden_review: bool) -> Result<(Value, String), BoxError> {
    let (mut package, manifest) = open(path)?;
    let mut retained = HashMap::new();
    verify(&mut package, &manifest, &mut retained)?;
    let report_bytes = retained
        .get(&manifest.report)
        .ok_or_else(|| format!("'{}' was not verified", manifest.report))?;
    let report = parse_json(report_bytes, &manifest.report)?;
    let review = parse_review(report_bytes, &manifest.report)?;
    source_groups(
        &manifest,
        retained
            .get(manifest.source_index.as_deref().unwrap_or(""))
            .map(|v| &v[..]),
    )
    .map(drop)
    .or_else(|error| match manifest.source_index {
        None => Ok(()),
        Some(_) => Err(error),
    })?;
    let review_markdown = std::str::from_utf8(
        retained
            .get(&manifest.review)
            .ok_or_else(|| format!("'{}' was not verified", manifest.review))?,
    )?;
    let reasons = review.stop_reasons(&manifest.content_policy, require_hidden_review);
    let sharing = &report["sharing_review"];
    let sharing_details = sharing.is_object().then(|| {
        json!({
            "required": sharing["required"],
            "revisions_present": sharing["revisions_present"],
            "revisions_included": sharing["revisions_included"],
            "deleted_text_included": sharing["deleted_text_included"],
            "revisions_policy": sharing["revisions_policy"],
        })
    });
    let report = json!({
        "status": "ok",
        "review_required": !reasons.is_empty(),
        "verified": true,
        "stop_reasons": reasons,
        "conversion_review_required": review.conversion,
        "revision_sharing_required": review.revision_sharing,
        "hidden_content_included": review.hidden_included,
        "conversion_review": {"required": review.conversion},
        "revision_sharing": {"required": review.revision_sharing, "details": sharing_details},
        "hidden_content": {
            "included": review.hidden_included,
            "require_review": require_hidden_review,
            "required": require_hidden_review && review.hidden_review_required(&manifest.content_policy),
        },
        "affected_parts": affected_parts(&manifest, &report),
        "source_file": manifest.source_file,
        "manifest_schema": manifest.schema,
        "parts": manifest.parts.iter().map(|p| p["id"].clone()).collect::<Vec<_>>(),
        "review_markdown": review_markdown,
    });
    Ok((report, manifest.identity))
}

fn load(path: &Path) -> Result<(Package, Manifest, Vec<u8>, Review, Vec<Value>), BoxError> {
    let (mut package, manifest) = open(path)?;
    let mut retained = HashMap::new();
    verify(&mut package, &manifest, &mut retained)?;
    let report_bytes = retained
        .get(&manifest.report)
        .ok_or_else(|| format!("'{}' was not verified", manifest.report))?
        .clone();
    let review = parse_review(&report_bytes, &manifest.report)?;
    let groups = source_groups(
        &manifest,
        retained
            .get(manifest.source_index.as_deref().unwrap_or(""))
            .map(Vec::as_slice),
    )?;
    Ok((package, manifest, report_bytes, review, groups))
}

/// Reads one part of a verified package. Without allow_review, a package that needs
/// review answers with the gate object and no body.
pub fn read(
    path: &Path,
    part: &str,
    allow_review: bool,
    source_detail: Option<&str>,
) -> Result<Value, BoxError> {
    read_with_hidden_review(path, part, allow_review, source_detail, true)
}

pub fn read_with_hidden_review(
    path: &Path,
    part: &str,
    allow_review: bool,
    source_detail: Option<&str>,
    require_hidden_review: bool,
) -> Result<Value, BoxError> {
    read_impl(
        path,
        part,
        allow_review,
        source_detail,
        None,
        require_hidden_review,
    )
}

/// Reads a part only when this operation opens the same verified package manifest.
pub fn read_with_review_identity(
    path: &Path,
    part: &str,
    expected_identity: &str,
    allow_review: bool,
) -> Result<Value, BoxError> {
    read_impl(
        path,
        part,
        allow_review,
        None,
        Some(expected_identity),
        true,
    )
}

fn read_impl(
    path: &Path,
    part: &str,
    allow_review: bool,
    source_detail: Option<&str>,
    expected_identity: Option<&str>,
    require_hidden_review: bool,
) -> Result<Value, BoxError> {
    let detail = match source_detail {
        None | Some("") => "none",
        Some(value @ ("full" | "compact" | "groups")) => value,
        Some(other) => {
            return err(format!(
                "unknown source_detail '{other}' (use full or compact)"
            ));
        }
    };
    let (mut package, manifest, report_bytes, review, groups) = load(path)?;
    if let Some(changed) = changed_package(&manifest, expected_identity) {
        return Ok(changed);
    }
    let target = manifest
        .parts
        .iter()
        .find(|p| p["id"].as_str() == Some(part))
        .ok_or_else(|| format!("AI package has no part '{part}'"))?
        .clone();
    let reasons = review.stop_reasons(&manifest.content_policy, require_hidden_review);
    if !reasons.is_empty() && !allow_review {
        let mut gated = gate(&reasons);
        gated["part_id"] = json!(part);
        gated["affected_parts"] = json!(affected_parts(
            &manifest,
            &parse_json(&report_bytes, &manifest.report)?
        ));
        return Ok(gated);
    }
    let markdown = verified_markdown(
        &mut package,
        &manifest,
        target["path"].as_str().unwrap_or_default(),
    )?;
    let mut result = json!({
        "status": "ok",
        "part_id": part,
        "markdown": markdown,
        "review_required": !reasons.is_empty(),
        "stop_reasons": reasons,
        "estimated_tokens": target["estimated_tokens"].clone(),
        "token_estimate_multiplier": manifest.token_estimate_multiplier,
    });
    if let Some(block) = target.get("table_block").filter(|value| !value.is_null()) {
        result["table_block"] = block.clone();
    }
    if detail == "groups" {
        result["sources"] = groups
            .into_iter()
            .find(|entry| entry["id"].as_str() == Some(part))
            .map(|mut entry| entry["groups"].take())
            .unwrap_or_else(|| json!([]));
        result["locations"] = target["locations"].clone();
    } else if detail != "none" {
        result["source_detail"] = json!(detail);
        if detail == "compact" {
            result["source_ranges"] = json!(compact_source_ranges(&target, &groups));
        }
        result["sources"] = sources_json(&target, &Value::Array(groups), detail);
        result["locations"] = target["locations"].clone();
    }
    Ok(result)
}

fn decode_entities(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let end = match tail.find(';') {
            Some(p) if p <= 10 && p >= 2 => p,
            _ => {
                out.push('&');
                rest = &rest[1..];
                continue;
            }
        };
        let entity = &tail[1..end];
        let decoded = match entity {
            "amp" => Some("&".to_string()),
            "lt" => Some("<".to_string()),
            "gt" => Some(">".to_string()),
            "quot" => Some("\"".to_string()),
            "apos" => Some("'".to_string()),
            "nbsp" => Some(" ".to_string()),
            _ if entity.starts_with('#') => {
                let numeric = &entity[1..];
                let code = numeric
                    .strip_prefix('x')
                    .or(numeric.strip_prefix('X'))
                    .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                    .or_else(|| numeric.parse::<u32>().ok());
                code.and_then(char::from_u32).map(|c| c.to_string())
            }
            _ => None,
        };
        match decoded {
            Some(text) => {
                out.push_str(&text);
                rest = &rest[at + entity.len() + 2..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn strip_markup(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut escaped = false;
    for ch in value.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '<' {
            out.push_str("\u{1}");
        } else {
            out.push(ch);
        }
    }
    let marked = out.replace('\u{1}', "<");
    let mut out = String::with_capacity(marked.len());
    let mut rest = marked.as_str();
    while let Some(at) = rest.find('<') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        match tail.find('>') {
            Some(end)
                if tail[1..end]
                    .trim_start_matches('/')
                    .split([' ', '>'])
                    .next()
                    .map_or(false, |tag| {
                        matches!(tag, "u" | "ins" | "del" | "sub" | "sup" | "br")
                    }) =>
            {
                rest = &tail[end + 1..];
            }
            _ => {
                out.push('<');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out.replace("**", "").replace("~~", "")
}

fn normalize(value: &str) -> String {
    decode_entities(&strip_markup(value))
        .chars()
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn collapse(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn compact_of(value: &str) -> String {
    value.chars().filter(|c| !c.is_whitespace()).collect()
}

fn heading_of(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    let hashes = trimmed.len() - trimmed.trim_start_matches('#').len();
    if hashes == 0 || hashes > 6 || !trimmed[hashes..].starts_with(' ') {
        return None;
    }
    let title = trimmed[hashes..].trim().trim_end_matches('#').trim();
    (!title.is_empty()).then(|| normalize(&collapse(&strip_markup(title))))
}

/// Searches every part of a verified package; gated like read.
pub fn search(path: &Path, query: &str, allow_review: bool) -> Result<Value, BoxError> {
    search_with_hidden_review(path, query, allow_review, true)
}

pub fn search_with_hidden_review(
    path: &Path,
    query: &str,
    allow_review: bool,
    require_hidden_review: bool,
) -> Result<Value, BoxError> {
    search_impl(path, query, allow_review, None, require_hidden_review)
}

/// Searches only when this operation opens the same verified package manifest.
pub fn search_with_review_identity(
    path: &Path,
    query: &str,
    expected_identity: &str,
    allow_review: bool,
) -> Result<Value, BoxError> {
    search_impl(path, query, allow_review, Some(expected_identity), true)
}

fn changed_package(manifest: &Manifest, expected_identity: Option<&str>) -> Option<Value> {
    expected_identity
        .filter(|expected| *expected != manifest.identity.as_str())
        .map(|_| json!({"status": "package-changed", "next_action": "package_review"}))
}

fn search_impl(
    path: &Path,
    query: &str,
    allow_review: bool,
    expected_identity: Option<&str>,
    require_hidden_review: bool,
) -> Result<Value, BoxError> {
    if query.trim().is_empty()
        || query.chars().take(MAX_SEARCH_QUERY_CHARS + 1).count() > MAX_SEARCH_QUERY_CHARS
    {
        return err("the search query must contain 1 to 4096 characters");
    }
    let (mut package, manifest, report_bytes, review, _groups) = load(path)?;
    if let Some(changed) = changed_package(&manifest, expected_identity) {
        return Ok(changed);
    }
    let reasons = review.stop_reasons(&manifest.content_policy, require_hidden_review);
    if !reasons.is_empty() && !allow_review {
        let mut gated = gate(&reasons);
        gated["query"] = json!(query);
        gated["affected_parts"] = json!(affected_parts(
            &manifest,
            &parse_json(&report_bytes, &manifest.report)?
        ));
        return Ok(gated);
    }
    let needle = normalize(&collapse(query));
    let spaced = needle.chars().any(|c| c.is_whitespace());
    let compact_needle = compact_of(&needle);
    let mut matches = Vec::new();
    let mut total_lines = 0usize;
    let mut truncated = false;
    'parts: for part in &manifest.parts {
        let markdown = verified_markdown(
            &mut package,
            &manifest,
            part["path"].as_str().unwrap_or_default(),
        )?;
        let mut found: Vec<Value> = Vec::new();
        let mut heading: Option<String> = None;
        let mut previous: Option<(usize, String, &str)> = None;
        let room = MAX_SEARCH_LINES.saturating_sub(total_lines);
        for (index, line) in markdown.lines().enumerate() {
            let searchable = normalize(line);
            let matched = searchable.contains(&needle)
                || if spaced {
                    collapse(&searchable).contains(&needle)
                } else {
                    compact_of(&searchable).contains(&compact_needle)
                };
            if matched {
                found.push(
                    json!({"number": index + 1, "text": preview_line(line), "heading": heading}),
                );
            } else if let Some((previous_index, previous_text, original)) = &previous {
                let joined = if spaced {
                    collapse(&format!("{previous_text} {searchable}"))
                } else {
                    compact_of(&format!("{previous_text}{searchable}"))
                };
                let hit = if spaced {
                    joined.contains(&needle)
                } else {
                    joined.contains(compact_needle.as_str())
                };
                if hit && !searchable.trim().is_empty() {
                    found.push(json!({"number": previous_index + 1, "text": preview_line(original), "heading": heading}));
                }
            }
            if found.len() > room {
                truncated = true;
                found.pop();
                break;
            }
            if let Some(title) = heading_of(line) {
                if index > 0 {
                    heading = Some(preview_line(&title).to_owned());
                }
            }
            if !searchable.trim().is_empty() {
                previous = Some((index, searchable, line));
            }
        }
        if !found.is_empty() {
            total_lines += found.len();
            matches.push(json!({
                "part_id": part["id"],
                "locations": part["locations"],
                "estimated_tokens": part["estimated_tokens"],
                "token_estimate_multiplier": manifest.token_estimate_multiplier,
                "lines": found,
            }));
        }
        if truncated {
            break 'parts;
        }
    }
    Ok(json!({
        "status": "ok",
        "query": query,
        "review_required": !reasons.is_empty(),
        "token_estimate_multiplier": manifest.token_estimate_multiplier,
        "match_count": matches.len(),
        "truncated": truncated,
        "matches": matches,
    }))
}

fn preview_line(text: &str) -> &str {
    let mut end = text.len().min(MAX_SEARCH_LINE_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::PathBuf;

    fn fixtures() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/DocRedock.Tests/Fixtures/AiPackage")
    }
    fn sample(version: &str) -> PathBuf {
        fixtures().join(format!("schema-{version}"))
    }
    fn copy_tree(source: &Path, target: &Path) {
        fs::create_dir_all(target).unwrap();
        for entry in fs::read_dir(source).unwrap() {
            let entry = entry.unwrap();
            let to = target.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_tree(&entry.path(), &to);
            } else {
                fs::copy(entry.path(), &to).unwrap();
            }
        }
    }
    struct Sample(tempfile::TempDir);
    impl std::ops::Deref for Sample {
        type Target = Path;
        fn deref(&self) -> &Path {
            self.0.path()
        }
    }
    fn copy(version: &str, name: &str) -> Sample {
        let directory = tempfile::Builder::new()
            .prefix(&format!("aipkg-{name}-"))
            .tempdir()
            .unwrap();
        copy_tree(&sample(version), directory.path());
        Sample(directory)
    }
    fn zip_of(dir: &Path, name: &str) -> tempfile::TempPath {
        use zip::write::SimpleFileOptions;
        let file = tempfile::Builder::new()
            .prefix(&format!("aipkg-{name}-"))
            .suffix(".zip")
            .tempfile()
            .unwrap();
        let mut writer = zip::ZipWriter::new(file.reopen().unwrap());
        let options = SimpleFileOptions::default();
        let mut files = Vec::new();
        walk(dir, Path::new(""), &mut files, &mut 0).unwrap();
        for name in files {
            writer
                .start_file(&name, options)
                .map_err(|e| format!("{e}"))
                .unwrap();
            writer
                .write_all(&fs::read(dir.join(&name)).unwrap())
                .unwrap();
        }
        writer.finish().unwrap();
        file.into_temp_path()
    }

    #[test]
    fn schema_1_0_directory_verifies_and_reviews() {
        let value = review(&sample("1.0")).unwrap();
        assert_eq!(value["review_required"], false);
        assert_eq!(value["stop_reasons"].as_array().unwrap().len(), 0);
        assert!(
            value["review_markdown"]
                .as_str()
                .unwrap()
                .contains("Conversion review")
        );
        assert_eq!(value["parts"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn schema_2_2_zip_reads_verified_part() {
        let path = zip_of(&sample("2.2"), "read22");
        let value = read(&path, "part-0003", false, Some("full")).unwrap();
        assert_eq!(value["status"], "ok");
        assert!(
            value["markdown"]
                .as_str()
                .unwrap()
                .contains("table_block: table-0001 3/3")
        );
        assert_eq!(value["estimated_tokens"], 104);
        assert!(!value["sources"].as_array().unwrap().is_empty());
        assert!(read(&path, "part-9999", false, None).is_err());
        assert!(
            read(&path, "part-0001", false, Some("compact")).unwrap()["sources"]
                .as_array()
                .unwrap()[0]
                .get("sources")
                .is_none()
        );
    }

    #[test]
    fn tampered_part_is_refused_with_no_text() {
        let dir = copy("2.2", "tamper");
        let part = dir.join("parts/0003.md");
        let mut text = fs::read_to_string(&part).unwrap();
        text = text.replace("| 商品077 | 249 | 6 |", "| 商品077 | 999 | 6 |");
        fs::write(&part, text).unwrap();
        let error = read(&dir, "part-0003", false, None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("parts/0003.md: sha256 mismatch"), "{error}");
        fs::write(dir.join("parts/0009.md"), "# planted\n").unwrap();
        let error = review(&dir).unwrap_err().to_string();
        assert!(
            error.contains("parts/0009.md: not listed in the manifest"),
            "{error}"
        );
    }

    #[test]
    fn review_required_gates_read_and_search_until_allowed() {
        let dir = copy("1.0", "gate");
        let report_path = dir.join("report.json");
        let report: Value =
            serde_json::from_str(&fs::read_to_string(&report_path).unwrap()).unwrap();
        let mut report = report.as_object().unwrap().clone();
        report["review"].as_object_mut().unwrap()["required"] = json!(true);
        let bytes = serde_json::to_vec(&report).unwrap();
        fs::write(&report_path, &bytes).unwrap();
        let mut manifest: Value =
            serde_json::from_str(&fs::read_to_string(dir.join("manifest.json")).unwrap()).unwrap();
        let entry = manifest["files"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|f| f["path"] == "report.json")
            .unwrap();
        entry["bytes"] = json!(bytes.len());
        entry["sha256"] = json!(sha256_hex(&bytes));
        fs::write(
            dir.join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();

        let gated = read(&dir, "part-0001", false, None).unwrap();
        assert_eq!(gated["status"], "review-required");
        assert_eq!(gated["next_action"], "package_review");
        assert!(gated.get("markdown").is_none());
        assert!(
            gated["stop_reasons"]
                .as_array()
                .unwrap()
                .contains(&json!("conversion_review"))
        );
        let gated = search(&dir, "DocRedock", false).unwrap();
        assert_eq!(gated["status"], "review-required");
        assert!(gated.get("matches").is_none());
        let shown = read(&dir, "part-0001", true, None).unwrap();
        assert!(shown["markdown"].as_str().unwrap().contains("DocRedock"));
        assert_eq!(shown["status"], "ok");
        let found = search(&dir, "DocRedock", true).unwrap();
        assert!(found["match_count"].as_u64().unwrap() >= 1);
        let (review_value, identity) = review_with_identity(&dir).unwrap();
        assert_eq!(review_value["review_required"], true);
        assert!(
            review_value["review_markdown"]
                .as_str()
                .unwrap()
                .contains("Conversion review")
        );
        let gated = read_with_review_identity(&dir, "part-0001", &identity, false).unwrap();
        assert_eq!(gated["status"], "review-required");
        assert!(gated.get("markdown").is_none());
        let shown = read_with_review_identity(&dir, "part-0001", &identity, true).unwrap();
        assert!(shown["markdown"].as_str().unwrap().contains("DocRedock"));
        let changed = search_with_review_identity(&dir, "DocRedock", "old-manifest", true).unwrap();
        assert_eq!(changed["status"], "package-changed");
        assert!(changed.get("matches").is_none());
    }

    #[test]
    fn search_finds_split_and_escaped_text() {
        let path = sample("1.0");
        let found = search(&path, "AIパッケージのサンプル", true).unwrap();
        assert!(found["match_count"].as_u64().unwrap() >= 1);
        let heading = &found["matches"][0]["lines"][0]["heading"];
        assert!(heading.is_null() || heading.as_str().unwrap().contains("概要"));
        assert!(search(&path, "存在しない語句クエリ", true).unwrap()["match_count"] == json!(0));
    }

    #[test]
    fn unsafe_packages_are_refused() {
        #[cfg(unix)]
        {
            let dir = copy("1.0", "symlink");
            std::os::unix::fs::symlink(dir.join("document.md"), dir.join("parts/linked.md"))
                .unwrap();
            assert!(review(&dir).unwrap_err().to_string().contains("symlink"));
        }

        let dir = copy("1.0", "traverse");
        let mut manifest: Value =
            serde_json::from_str(&fs::read_to_string(dir.join("manifest.json")).unwrap()).unwrap();
        manifest["files"].as_array_mut().unwrap()[1]["path"] = json!("../escape.md");
        fs::write(
            dir.join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        assert!(
            review(&dir)
                .unwrap_err()
                .to_string()
                .contains("unsafe path")
        );

        assert!(check_names(["parts/0001.md", "PARTS/0001.md"].into_iter(), "parts").is_err());
    }

    #[test]
    fn package_token_estimates_must_be_bounded_counts() {
        let mut manifest: Value =
            serde_json::from_slice(&fs::read(sample("2.2").join("manifest.json")).unwrap())
                .unwrap();
        for invalid in [
            json!(-1),
            json!(i64::from(i32::MAX) + 1),
            json!({"text": "unrecognized"}),
        ] {
            manifest["parts"][0]["estimated_tokens"] = invalid;
            let error = parse_manifest(&serde_json::to_vec(&manifest).unwrap())
                .err()
                .unwrap();
            assert!(error.to_string().contains("parts[0].estimated_tokens"));
        }
        for valid in [Value::Null, json!(0), json!(i32::MAX)] {
            manifest["parts"][0]["estimated_tokens"] = valid.clone();
            let parsed = parse_manifest(&serde_json::to_vec(&manifest).unwrap()).unwrap();
            assert_eq!(parsed.parts[0]["estimated_tokens"], valid);
        }
    }

    #[test]
    fn duplicate_json_keys_are_rejected_in_the_review_report() {
        assert!(
            parse_review(
                br#"{"schema_version":"1.2","review":{"required":true,"required":false}}"#,
                "report.json"
            )
            .err()
            .unwrap()
            .to_string()
            .contains("appears twice")
        );
    }

    #[test]
    fn review_content_cannot_alias_a_document_part() {
        let mut manifest: Value =
            serde_json::from_slice(&fs::read(sample("2.2").join("manifest.json")).unwrap())
                .unwrap();
        for path in ["document.md", "parts/0001.md"] {
            manifest["review"] = json!(path);
            let error = parse_manifest(&serde_json::to_vec(&manifest).unwrap())
                .err()
                .unwrap();
            assert!(error.to_string().contains("Package file roles"));
        }
    }

    #[test]
    fn positive_sharing_and_hidden_flags_gate_text_without_a_required_flag() {
        let positive_sharing = br#"{"schema_version":"1.2","review":{"required":false},"sharing_review":{"required":false,
            "revisions_present":true,"revisions_included":true,"deleted_text_included":true,"revisions_policy":"markup"}}"#;
        let review = parse_review(positive_sharing, "report.json").unwrap();
        assert_eq!(review.stop_reasons("visible", false), ["revision_sharing"]);
        let hidden = br#"{"schema_version":"1.2","review":{"required":false},"summary":{"hidden_content_included":true}}"#;
        let review = parse_review(hidden, "report.json").unwrap();
        assert_eq!(review.stop_reasons("visible", true), ["hidden_content"]);
        assert!(review.stop_reasons("visible", false).is_empty());
    }

    #[test]
    fn repeatedly_referenced_package_locations_are_bounded() {
        let mut manifest: Value =
            serde_json::from_slice(&fs::read(sample("2.2").join("manifest.json")).unwrap())
                .unwrap();
        manifest["locations"][0]["label"] = json!("x".repeat(1 << 20));
        let part = manifest["parts"][0].clone();
        manifest["parts"] = json!(vec![part; 9]);
        let error = parse_manifest(&serde_json::to_vec(&manifest).unwrap())
            .err()
            .unwrap();
        assert!(error.to_string().contains("metadata limit"));
    }
}
