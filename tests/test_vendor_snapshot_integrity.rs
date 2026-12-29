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
const REQUIRED_OWNED_RULES: &[&str] = &[
    "vendor-cargo-deps/README.md !whitespace",
    "vendor-cargo-deps/**/SOURCE !whitespace",
    "vendor-cargo-deps/**/SOURCE.json !whitespace",
    "vendor-cargo-deps/aspen-render/source/Cargo.toml !whitespace",
    "vendor-cargo-deps/host-control/crates/host-control-core/Cargo.toml !whitespace",
    "vendor-cargo-deps/animus/source.ncl !whitespace",
    "vendor-cargo-deps/animus/Cargo.toml !whitespace",
    "vendor-cargo-deps/animus/crates/*/Cargo.toml !whitespace",
    "vendor-cargo-deps/rats/Cargo.toml !whitespace",
];

fn repository_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn collect_files(root: &Path, directory: &Path, files: &mut Vec<PathBuf>) -> Result<(), Box<dyn Error>> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let relative = path.strip_prefix(root)?.to_path_buf();
        if entry.file_type()?.is_dir() {
            collect_files(root, &path, files)?;
        } else {
            files.push(relative);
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

#[test]
fn vendor_source_selections_cover_snapshot_inventory() -> TestResult {
    let root = repository_root();
    for source_root in SNAPSHOT_SOURCE_ROOTS {
        let snapshot_root = root.join(source_root);
        let paths =
            parse_source_paths(&snapshot_root.join("SOURCE")).map_err(|error| format!("{source_root}: {error}"))?;
        let mut unique = BTreeSet::new();
        for path in &paths {
            if !unique.insert(path.clone()) {
                return Err(format!("{source_root}: duplicate SOURCE path {path}").into());
            }
        }

        let mut files = Vec::new();
        collect_files(&snapshot_root, &snapshot_root, &mut files)?;
        for path in &paths {
            let relative = Path::new(path);
            let target = snapshot_root.join(relative);
            if !target.exists() {
                return Err(format!("{source_root}: SOURCE path is missing from snapshot: {path}").into());
            }
            if target.is_dir() && !files.iter().any(|file| file.starts_with(relative)) {
                return Err(format!("{source_root}: SOURCE directory is empty: {path}").into());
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
                return Err(
                    format!("{source_root}: snapshot file is not covered by SOURCE paths: {}", file.display()).into()
                );
            }
        }
    }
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
    let files = metadata["files"].as_object().ok_or("aspen-render SOURCE.json has no files map")?;
    for (relative, expected) in files {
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
    }
    Ok(())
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
