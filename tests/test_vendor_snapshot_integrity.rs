//! Guards the vendored snapshot selections and their compile-time inputs.
//!
//! Snapshot metadata must account for every file that is present, and Rust
//! `include_str!`/`include_bytes!` inputs inside the trimmed Mantle snapshot
//! must remain present. Lattice-owned vendor metadata and normalized manifests
//! must also stay under normal whitespace checks rather than inheriting the
//! upstream snapshot exemption.

use std::collections::BTreeSet;
use std::error::Error;
use std::fs;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

type TestResult = Result<(), Box<dyn Error>>;

const SNAPSHOT_SOURCE_ROOTS: &[&str] = &[
    "vendor-cargo-deps/basalt",
    "vendor-cargo-deps/bounded-exec",
    "vendor-cargo-deps/hardened-wasmtime-runtime",
    "vendor-cargo-deps/host-control",
    "vendor-cargo-deps/mantle",
    "vendor-cargo-deps/rats/source",
];

const BROAD_VENDOR_RULE: &str = "vendor-cargo-deps/*/** whitespace=-trailing-space";
const TOON_BROAD_RULE: &str = "src/vendor-cargo-deps/toon-format/** whitespace=-trailing-space";
const REQUIRED_OWNED_RULES: &[&str] = &[
    "vendor-cargo-deps/README.md !whitespace",
    "vendor-cargo-deps/**/SOURCE !whitespace",
    "vendor-cargo-deps/**/SOURCE.json !whitespace",
    "vendor-cargo-deps/aspen-render/source/Cargo.toml !whitespace",
    "vendor-cargo-deps/host-control/crates/host-control-core/Cargo.toml !whitespace",
    "vendor-cargo-deps/animus/source.ncl !whitespace",
    "vendor-cargo-deps/animus/UPSTREAM-FILES.b3 !whitespace",
    "vendor-cargo-deps/animus/Cargo.toml !whitespace",
    "vendor-cargo-deps/animus/crates/*/Cargo.toml !whitespace",
    "vendor-cargo-deps/rats/Cargo.toml !whitespace",
];
const REQUIRED_TOON_OWNED_RULES: &[&str] = &[
    "src/vendor-cargo-deps/toon-format/Cargo.toml !whitespace",
    "src/vendor-cargo-deps/toon-format/PATCH.md !whitespace",
    "src/vendor-cargo-deps/toon-format/SOURCE.ncl !whitespace",
    "src/vendor-cargo-deps/toon-format/UPSTREAM-FILES.b3 !whitespace",
];
const TOON_OWNED_FILES: &[&str] = &["Cargo.toml", "PATCH.md", "SOURCE.ncl", "UPSTREAM-FILES.b3"];

fn repository_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn collect_files(root: &Path, directory: &Path, files: &mut Vec<PathBuf>) -> Result<(), Box<dyn Error>> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let relative = path.strip_prefix(root)?.to_path_buf();
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            return Err(format!("snapshot contains forbidden symlink entry: {}", path.display()).into());
        }
        if file_type.is_dir() {
            collect_files(root, &path, files)?;
        } else if file_type.is_file() {
            files.push(relative);
        } else {
            return Err(format!("snapshot contains unsupported entry type: {}", path.display()).into());
        }
    }
    Ok(())
}

fn validate_source_path(path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err("empty SOURCE path".to_string());
    }
    let relative = Path::new(path);
    if relative.is_absolute() || path.contains('\\') {
        return Err(format!("SOURCE path must be relative: {path}"));
    }
    if relative.components().any(|component| !matches!(component, Component::Normal(_))) {
        return Err(format!("SOURCE path must contain only normal components: {path}"));
    }
    Ok(())
}

fn parse_source_paths(source_path: &Path) -> Result<Vec<String>, Box<dyn Error>> {
    let text = fs::read_to_string(source_path)?;
    let mut has_name = false;
    let mut has_repository = false;
    let mut has_revision = false;
    let mut in_paths = false;
    let mut saw_paths = false;
    let mut paths = Vec::new();
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("name: ") {
            has_name = !value.trim().is_empty();
            continue;
        }
        if let Some(value) = line.strip_prefix("repository: ") {
            has_repository = !value.trim().is_empty();
            continue;
        }
        if let Some(value) = line.strip_prefix("revision: ") {
            has_revision = !value.trim().is_empty();
            continue;
        }
        if line == "paths:" {
            in_paths = true;
            saw_paths = true;
            continue;
        }
        if in_paths {
            if let Some(path) = line.strip_prefix("- ") {
                validate_source_path(path)?;
                paths.push(path.to_string());
            } else if !line.trim().is_empty() {
                in_paths = false;
            }
        }
    }
    if !has_name || !has_repository || !has_revision || !saw_paths || paths.is_empty() {
        return Err(format!("{} has incomplete SOURCE metadata", source_path.display()).into());
    }
    Ok(paths)
}

fn validate_snapshot_source_root(snapshot_root: &Path, label: &str) -> Result<(), Box<dyn Error>> {
    let source_path = snapshot_root.join("SOURCE");
    let source_meta = fs::symlink_metadata(&source_path)?;
    if source_meta.file_type().is_symlink() || !source_meta.is_file() {
        return Err(format!("{label}: SOURCE must be a non-symlink regular file").into());
    }
    let paths = parse_source_paths(&source_path).map_err(|error| format!("{label}: {error}"))?;
    let mut unique = BTreeSet::new();
    for path in &paths {
        if !unique.insert(path.clone()) {
            return Err(format!("{label}: duplicate SOURCE path {path}").into());
        }
    }

    let mut files = Vec::new();
    collect_files(snapshot_root, snapshot_root, &mut files)?;
    for path in &paths {
        let relative = Path::new(path);
        let target = snapshot_root.join(relative);
        let metadata = fs::symlink_metadata(&target)
            .map_err(|error| format!("{label}: SOURCE path is missing from snapshot: {path}: {error}"))?;
        if metadata.file_type().is_symlink() {
            return Err(format!("{label}: SOURCE path is a symlink: {path}").into());
        }
        if !metadata.is_dir() && !metadata.is_file() {
            return Err(format!("{label}: SOURCE path has unsupported type: {path}").into());
        }
        if metadata.is_dir() && !files.iter().any(|file| file.starts_with(relative)) {
            return Err(format!("{label}: SOURCE directory is empty: {path}").into());
        }
    }
    for file in files {
        if file == Path::new("SOURCE") {
            continue;
        }
        let covered = paths.iter().any(|path| {
            let relative = Path::new(path);
            file == relative || file.starts_with(relative)
        });
        if !covered {
            return Err(format!("{label}: snapshot file is not covered by SOURCE paths: {}", file.display()).into());
        }
    }
    Ok(())
}

#[test]
fn vendor_source_selections_cover_snapshot_inventory() -> TestResult {
    let root = repository_root();
    for source_root in SNAPSHOT_SOURCE_ROOTS {
        let snapshot_root = root.join(source_root);
        validate_snapshot_source_root(&snapshot_root, source_root)?;
    }
    validate_animus_file_inventory(&root.join("vendor-cargo-deps/animus"))?;
    Ok(())
}

#[test]
fn vendor_snapshot_inventory_rejects_symlinked_selected_paths() -> TestResult {
    let temp = tempfile::tempdir()?;
    let snapshot_root = temp.path().join("snapshot");
    fs::create_dir_all(&snapshot_root)?;
    fs::write(
        snapshot_root.join("SOURCE"),
        "name: fixture\nrepository: fixture://source\nrevision: fixture\npaths:\n- linked\n",
    )?;
    let outside = temp.path().join("outside.txt");
    fs::write(&outside, "outside")?;
    std::os::unix::fs::symlink(&outside, snapshot_root.join("linked"))?;
    assert!(validate_snapshot_source_root(&snapshot_root, "fixture").is_err());
    Ok(())
}

fn skip_normal_string(bytes: &[u8], mut index: usize) -> usize {
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index = index.saturating_add(2),
            b'"' => return index.saturating_add(1),
            _ => index = index.saturating_add(1),
        }
    }
    bytes.len()
}

fn skip_char_literal(bytes: &[u8], quote: usize) -> Option<usize> {
    let next = quote.checked_add(1)?;
    if bytes.get(next) == Some(&b'\\') {
        let mut index = next.checked_add(1)?;
        while index < bytes.len() {
            if bytes[index] == b'\'' {
                return Some(index.saturating_add(1));
            }
            if bytes[index] == b'\n' {
                return None;
            }
            index = index.saturating_add(1);
        }
        return None;
    }
    let tail = std::str::from_utf8(&bytes[next..]).ok()?;
    let character = tail.chars().next()?;
    let end = next.checked_add(character.len_utf8())?;
    (bytes.get(end) == Some(&b'\'')).then_some(end.saturating_add(1))
}

fn skip_raw_string(bytes: &[u8], r_index: usize) -> Option<usize> {
    if bytes.get(r_index) != Some(&b'r') {
        return None;
    }
    let mut index = r_index.checked_add(1)?;
    let mut hashes = 0usize;
    while bytes.get(index) == Some(&b'#') {
        hashes = hashes.saturating_add(1);
        index = index.saturating_add(1);
    }
    if bytes.get(index) != Some(&b'"') {
        return None;
    }
    index = index.saturating_add(1);
    let mut delimiter = Vec::with_capacity(hashes.saturating_add(1));
    delimiter.push(b'"');
    delimiter.extend(std::iter::repeat_n(b'#', hashes));
    let end = bytes
        .get(index..)?
        .windows(delimiter.len())
        .position(|window| window == delimiter.as_slice())
        .map(|offset| index.saturating_add(offset).saturating_add(delimiter.len()))?;
    Some(end)
}

fn skip_non_code(bytes: &[u8], index: usize) -> Option<usize> {
    let rest = bytes.get(index..)?;
    if rest.starts_with(b"//") {
        return Some(
            rest.iter()
                .position(|byte| *byte == b'\n')
                .map(|offset| index.saturating_add(offset).saturating_add(1))
                .unwrap_or(bytes.len()),
        );
    }
    if rest.starts_with(b"/*") {
        let mut cursor = index.saturating_add(2);
        let mut depth = 1usize;
        while cursor.saturating_add(1) < bytes.len() && depth > 0 {
            if bytes.get(cursor..cursor.saturating_add(2)) == Some(b"/*") {
                depth = depth.saturating_add(1);
                cursor = cursor.saturating_add(2);
            } else if bytes.get(cursor..cursor.saturating_add(2)) == Some(b"*/") {
                depth = depth.saturating_sub(1);
                cursor = cursor.saturating_add(2);
            } else {
                cursor = cursor.saturating_add(1);
            }
        }
        return Some(cursor);
    }
    match *rest.first()? {
        b'"' => Some(skip_normal_string(bytes, index.saturating_add(1))),
        b'\'' => skip_char_literal(bytes, index),
        b'b' => {
            if bytes.get(index.saturating_add(1)) == Some(&b'"') {
                Some(skip_normal_string(bytes, index.saturating_add(2)))
            } else if bytes.get(index.saturating_add(1)) == Some(&b'\'') {
                skip_char_literal(bytes, index.saturating_add(1))
            } else if bytes.get(index.saturating_add(1)) == Some(&b'r') {
                skip_raw_string(bytes, index.saturating_add(1))
            } else {
                None
            }
        }
        b'r' => skip_raw_string(bytes, index),
        _ => None,
    }
}

fn skip_whitespace(bytes: &[u8], mut index: usize) -> usize {
    while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
        index = index.saturating_add(1);
    }
    index
}

fn find_matching_paren(bytes: &[u8], open: usize) -> Option<usize> {
    let mut index = open.checked_add(1)?;
    let mut depth = 1usize;
    while index < bytes.len() {
        if let Some(end) = skip_non_code(bytes, index) {
            index = end;
            continue;
        }
        match bytes[index] {
            b'(' => depth = depth.saturating_add(1),
            b')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
        index = index.saturating_add(1);
    }
    None
}

fn parse_string_literal(text: &str) -> Option<String> {
    let inner = text.strip_prefix('"')?.strip_suffix('"')?;
    let mut value = String::new();
    let mut characters = inner.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            value.push(character);
            continue;
        }
        match characters.next()? {
            'n' => value.push('\n'),
            'r' => value.push('\r'),
            't' => value.push('\t'),
            '0' => value.push('\0'),
            '\\' => value.push('\\'),
            '"' => value.push('"'),
            '\'' => value.push('\''),
            _ => return None,
        }
    }
    Some(value)
}

fn split_top_level_commas(text: &str) -> Option<Vec<&str>> {
    let bytes = text.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut index = 0usize;
    let mut depth = 0usize;
    while index < bytes.len() {
        if let Some(end) = skip_non_code(bytes, index) {
            index = end;
            continue;
        }
        match bytes[index] {
            b'(' | b'[' | b'{' => depth = depth.saturating_add(1),
            b')' | b']' | b'}' => depth = depth.checked_sub(1)?,
            b',' if depth == 0 => {
                parts.push(&text[start..index]);
                start = index.saturating_add(1);
            }
            _ => {}
        }
        index = index.saturating_add(1);
    }
    parts.push(&text[start..]);
    Some(parts)
}

fn resolve_include_argument(file: &Path, argument: &str) -> Option<PathBuf> {
    let argument = argument.trim();
    if let Some(value) = parse_string_literal(argument) {
        return file.parent().map(|parent| parent.join(value));
    }
    let inner = argument.strip_prefix("concat!(")?.strip_suffix(')')?;
    let parts = split_top_level_commas(inner)?;
    let mut manifest_directory = false;
    let mut parts_trimmed = Vec::new();
    for part in parts {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let compact: String = part.chars().filter(|character| !character.is_whitespace()).collect();
        if compact == "env!(\"CARGO_MANIFEST_DIR\")" {
            if manifest_directory || !parts_trimmed.is_empty() {
                return None;
            }
            manifest_directory = true;
        } else if compact == "env!(\"OUT_DIR\")" || compact.contains("env!") {
            return None;
        } else {
            parts_trimmed.push(parse_string_literal(part)?);
        }
    }
    if parts_trimmed.is_empty() {
        return None;
    }
    let joined = parts_trimmed.concat();
    if manifest_directory {
        let mut directory = file.parent()?;
        loop {
            if directory.join("Cargo.toml").is_file() {
                return Some(directory.join(joined.trim_start_matches('/')));
            }
            directory = directory.parent()?;
        }
    }
    if joined.starts_with('/') {
        return None;
    }
    file.parent().map(|parent| parent.join(joined))
}

fn scan_include_macros(file: &Path, source: &str, missing: &mut Vec<String>) {
    let bytes = source.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        if let Some(end) = skip_non_code(bytes, index) {
            index = end;
            continue;
        }
        let character = bytes[index];
        if !character.is_ascii_alphabetic() && character != b'_' {
            index = index.saturating_add(1);
            continue;
        }
        let start = index;
        index = index.saturating_add(1);
        while bytes.get(index).is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_') {
            index = index.saturating_add(1);
        }
        let identifier = &source[start..index];
        if identifier != "include_str" && identifier != "include_bytes" {
            continue;
        }
        let bang = skip_whitespace(bytes, index);
        if bytes.get(bang) != Some(&b'!') {
            continue;
        }
        let open = skip_whitespace(bytes, bang.saturating_add(1));
        if bytes.get(open) != Some(&b'(') {
            continue;
        }
        let Some(close) = find_matching_paren(bytes, open) else {
            continue;
        };
        let argument = &source[open.saturating_add(1)..close];
        if let Some(resolved) = resolve_include_argument(file, argument)
            && !resolved.exists()
        {
            let line = source[..start].bytes().filter(|byte| *byte == b'\n').count().saturating_add(1);
            missing.push(format!("{}:{line}: missing include path {}", file.display(), resolved.display()));
        }
        index = close.saturating_add(1);
    }
}

#[test]
fn vendor_compile_time_include_inputs_exist() -> TestResult {
    let root = repository_root().join("vendor-cargo-deps/mantle");
    let mut files = Vec::new();
    collect_files(&root, &root, &mut files)?;
    let mut missing = Vec::new();
    for relative in files {
        if relative.extension() != Some(std::ffi::OsStr::new("rs")) {
            continue;
        }
        let path = root.join(&relative);
        let source = fs::read_to_string(&path)?;
        scan_include_macros(&path, &source, &mut missing);
    }
    if !missing.is_empty() {
        return Err(format!("vendor snapshot has missing compile-time inputs:\n{}", missing.join("\n")).into());
    }
    Ok(())
}

fn check_no_trailing_whitespace(path: &Path) -> Result<(), String> {
    let text = fs::read_to_string(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    for (line_number, line) in text.lines().enumerate() {
        if line.ends_with(' ') || line.ends_with('\t') {
            return Err(format!("{}:{} has trailing whitespace", path.display(), line_number.saturating_add(1)));
        }
    }
    Ok(())
}

#[test]
fn aspen_render_snapshot_matches_source_hashes() -> TestResult {
    let root = repository_root().join("vendor-cargo-deps/aspen-render");
    let metadata: serde_json::Value = serde_json::from_str(&fs::read_to_string(root.join("SOURCE.json"))?)?;
    for field in ["repository", "revision", "archive_url", "archive_blake3", "wrapper"] {
        if metadata[field].as_str().is_none_or(|value| value.is_empty()) {
            return Err(format!("aspen-render SOURCE.json has incomplete metadata field {field}").into());
        }
    }
    if metadata["selection"].as_array().is_none_or(|selection| selection.is_empty()) {
        return Err("aspen-render SOURCE.json has no selection".into());
    }
    let files = metadata["files"].as_object().ok_or("aspen-render SOURCE.json has no files map")?;
    let mut listed = BTreeSet::new();
    for (relative, expected) in files {
        validate_source_path(relative).map_err(|error| format!("aspen-render SOURCE.json: {error}"))?;
        let expected = expected.as_str().ok_or("aspen-render SOURCE.json has a non-string hash")?;
        let path = root.join(relative);
        let bytes = fs::read(&path).map_err(|error| format!("read {}: {error}", path.display()))?;
        let actual = blake3::hash(&bytes).to_hex();
        if actual.as_str() != expected {
            return Err(format!(
                "aspen-render snapshot hash mismatch for {relative}: expected {expected}, got {actual}"
            )
            .into());
        }
        listed.insert(relative.clone());
    }
    let mut files_on_disk = Vec::new();
    collect_files(&root, &root, &mut files_on_disk)?;
    let mut actual = BTreeSet::new();
    for relative in files_on_disk {
        if relative == Path::new("SOURCE.json") {
            continue;
        }
        let relative = relative.to_str().ok_or("aspen-render file path is not UTF-8")?.replace('\\', "/");
        actual.insert(relative);
    }
    if actual != listed {
        return Err(format!(
            "aspen-render SOURCE.json file inventory mismatch: listed={} actual={}",
            listed.len(),
            actual.len()
        )
        .into());
    }
    Ok(())
}

#[test]
fn toon_snapshot_matches_upstream_manifest_and_keeps_owned_files_separate() -> TestResult {
    let root = repository_root().join("src/vendor-cargo-deps/toon-format");
    let manifest = fs::read_to_string(root.join("UPSTREAM-FILES.b3"))?;
    let mut listed = BTreeSet::new();
    for line in manifest.lines() {
        let (expected, relative) = line.split_once("  ./").ok_or("malformed TOON upstream manifest line")?;
        validate_source_path(relative).map_err(|error| format!("TOON upstream manifest: {error}"))?;
        if !listed.insert(relative.to_owned()) {
            return Err(format!("duplicate TOON upstream manifest path: {relative}").into());
        }
        let bytes = fs::read(root.join(relative)).map_err(|error| format!("read {relative}: {error}"))?;
        let actual = blake3::hash(&bytes).to_hex();
        if actual.as_str() != expected {
            return Err(format!("TOON snapshot hash mismatch for {relative}: expected {expected}, got {actual}").into());
        }
    }
    let mut files_on_disk = Vec::new();
    collect_files(&root, &root, &mut files_on_disk)?;
    let mut actual = BTreeSet::new();
    for relative in files_on_disk {
        let relative = relative.to_str().ok_or("TOON snapshot file path is not UTF-8")?.replace('\\', "/");
        if TOON_OWNED_FILES.contains(&relative.as_str()) {
            continue;
        }
        actual.insert(relative);
    }
    if actual != listed {
        return Err(
            format!("TOON snapshot inventory mismatch: manifest={} actual={}", listed.len(), actual.len()).into()
        );
    }
    Ok(())
}

fn validate_animus_file_inventory(root: &Path) -> TestResult {
    let manifest = fs::read_to_string(root.join("UPSTREAM-FILES.b3"))?;
    let mut listed = BTreeSet::new();
    for line in manifest.lines() {
        let (expected, relative) = line.split_once("  ./").ok_or("malformed Animus file inventory line")?;
        validate_source_path(relative).map_err(|error| format!("Animus file inventory: {error}"))?;
        if !listed.insert(relative.to_owned()) {
            return Err(format!("duplicate Animus file inventory path: {relative}").into());
        }
        let bytes = fs::read(root.join(relative)).map_err(|error| format!("read {relative}: {error}"))?;
        let actual = blake3::hash(&bytes).to_hex();
        if actual.as_str() != expected {
            return Err(
                format!("Animus snapshot hash mismatch for {relative}: expected {expected}, got {actual}").into()
            );
        }
    }
    let mut files_on_disk = Vec::new();
    collect_files(root, root, &mut files_on_disk)?;
    let mut actual = BTreeSet::new();
    for relative in files_on_disk {
        let relative = relative.to_str().ok_or("Animus snapshot file path is not UTF-8")?.replace('\\', "/");
        if relative == "UPSTREAM-FILES.b3" {
            continue;
        }
        actual.insert(relative);
    }
    if actual != listed {
        return Err(format!("Animus file inventory mismatch: listed={} actual={}", listed.len(), actual.len()).into());
    }
    Ok(())
}

#[test]
fn animus_snapshot_metadata_matches_crate_inventory() -> TestResult {
    let root = repository_root().join("vendor-cargo-deps/animus");
    let evaluated = lattice::nickel::evaluate_file(&root.join("source.ncl"))?;
    let metadata = evaluated.as_object().ok_or("animus source.ncl must evaluate to a record")?;
    for field in [
        "repository",
        "revision",
        "source_archive_blake3",
        "source_archive_format",
    ] {
        if metadata.get(field).and_then(serde_json::Value::as_str).is_none_or(|value| value.is_empty()) {
            return Err(format!("animus source.ncl has incomplete metadata field {field}").into());
        }
    }
    let crates = metadata
        .get("crates")
        .and_then(serde_json::Value::as_array)
        .ok_or("animus source.ncl has no crates array")?;
    let mut listed = BTreeSet::new();
    for value in crates {
        let name = value.as_str().ok_or("animus source.ncl crate name is not a string")?;
        if name.is_empty() || !listed.insert(name.to_owned()) {
            return Err(format!("animus source.ncl has an invalid or duplicate crate: {name}").into());
        }
        if !root.join("crates").join(name).join("Cargo.toml").is_file() {
            return Err(format!("animus crate manifest is missing for {name}").into());
        }
    }
    let mut actual = BTreeSet::new();
    for entry in fs::read_dir(root.join("crates"))? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| "animus crate directory name is not UTF-8".to_string())?;
            actual.insert(name);
        }
    }
    if actual != listed {
        return Err(
            format!("animus crate inventory mismatch: metadata={} actual={}", listed.len(), actual.len()).into()
        );
    }
    let workspace = fs::read_to_string(root.join("Cargo.toml"))?;
    for name in &listed {
        if !workspace.contains(&format!("crates/{name}")) {
            return Err(format!("animus workspace manifest omits crate {name}").into());
        }
    }
    validate_animus_file_inventory(&root)
}

#[test]
fn lattice_owned_vendor_metadata_stays_under_whitespace_checks() -> TestResult {
    let root = repository_root();
    let attributes = fs::read_to_string(root.join(".gitattributes"))?;
    let rules: Vec<&str> = attributes
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    let broad_position = rules
        .iter()
        .position(|rule| *rule == BROAD_VENDOR_RULE)
        .ok_or("missing broad vendor snapshot whitespace rule")?;
    for required in REQUIRED_OWNED_RULES {
        let position = rules
            .iter()
            .position(|rule| rule == required)
            .ok_or_else(|| format!("missing Lattice-owned vendor whitespace rule: {required}"))?;
        if position <= broad_position {
            return Err(format!("Lattice-owned vendor rule must follow the broad snapshot rule: {required}").into());
        }
    }
    let toon_broad_position = rules
        .iter()
        .position(|rule| *rule == TOON_BROAD_RULE)
        .ok_or("missing broad TOON snapshot whitespace rule")?;
    for required in REQUIRED_TOON_OWNED_RULES {
        let position = rules
            .iter()
            .position(|rule| rule == required)
            .ok_or_else(|| format!("missing Lattice-owned TOON whitespace rule: {required}"))?;
        if position <= toon_broad_position {
            return Err(format!("Lattice-owned TOON rule must follow the TOON snapshot rule: {required}").into());
        }
    }
    if attributes.contains("vendor-cargo-deps/animus/crates/**/Cargo.toml") {
        return Err("Animus crate manifest rule must not match upstream fixture manifests".into());
    }

    let mut metadata = vec![root.join("vendor-cargo-deps/README.md")];
    for relative_root in SNAPSHOT_SOURCE_ROOTS {
        metadata.push(root.join(relative_root).join("SOURCE"));
    }
    metadata.extend([
        root.join("vendor-cargo-deps/aspen-render/SOURCE.json"),
        root.join("vendor-cargo-deps/aspen-render/source/Cargo.toml"),
        root.join("vendor-cargo-deps/host-control/crates/host-control-core/Cargo.toml"),
        root.join("vendor-cargo-deps/animus/Cargo.toml"),
        root.join("vendor-cargo-deps/animus/source.ncl"),
        root.join("vendor-cargo-deps/rats/Cargo.toml"),
        root.join("src/vendor-cargo-deps/toon-format/Cargo.toml"),
        root.join("src/vendor-cargo-deps/toon-format/PATCH.md"),
        root.join("src/vendor-cargo-deps/toon-format/SOURCE.ncl"),
        root.join("src/vendor-cargo-deps/toon-format/UPSTREAM-FILES.b3"),
    ]);
    let animus_crates = root.join("vendor-cargo-deps/animus/crates");
    for entry in fs::read_dir(animus_crates)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            let manifest = entry.path().join("Cargo.toml");
            if manifest.is_file() {
                metadata.push(manifest);
            }
        }
    }
    for path in metadata {
        check_no_trailing_whitespace(&path)?;
    }
    Ok(())
}

#[test]
fn animus_file_inventory_rejects_extra_or_symlinked_files() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::write(root.join("source.ncl"), "{}")?;
    let hash = blake3::hash(&fs::read(root.join("source.ncl"))?).to_hex();
    fs::write(root.join("UPSTREAM-FILES.b3"), format!("{hash}  ./source.ncl\n"))?;
    validate_animus_file_inventory(root)?;
    fs::write(root.join("build.rs"), "fn main() {}")?;
    assert!(validate_animus_file_inventory(root).is_err());
    fs::remove_file(root.join("build.rs"))?;
    let outside = temp.path().join("outside");
    fs::write(&outside, "outside")?;
    std::os::unix::fs::symlink(&outside, root.join("linked"))?;
    assert!(validate_animus_file_inventory(root).is_err());
    Ok(())
}
