fn contains_import_token(source: &str) -> bool {
    let bytes = source.as_bytes();
    let mut index = 0usize;
    let mut is_inside_string = false;
    let mut is_inside_comment = false;
    let mut is_escaped = false;
    while index < bytes.len() {
        let byte = bytes[index];
        if is_inside_comment {
            is_inside_comment = byte != b'\n';
            index = index.saturating_add(1);
            continue;
        }
        if is_inside_string {
            match (is_escaped, byte) {
                (true, _) => is_escaped = false,
                (false, b'\\') => is_escaped = true,
                (false, b'"') => is_inside_string = false,
                (false, _) => {}
            }
            index = index.saturating_add(1);
            continue;
        }
        if byte == b'#' {
            is_inside_comment = true;
            index = index.saturating_add(1);
            continue;
        }
        if byte == b'"' {
            is_inside_string = true;
            index = index.saturating_add(1);
            continue;
        }
        if byte.is_ascii_alphabetic() || byte == b'_' {
            let start = index;
            index = index.saturating_add(1);
            while index < bytes.len() && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_') {
                index = index.saturating_add(1);
            }
            if &bytes[start..index] == IMPORT_TOKEN {
                return true;
            }
            continue;
        }
        index = index.saturating_add(1);
    }
    false
}

fn validate_runtime_files(root: &std::path::Path, manifest: &super::model::Manifest) -> Result<(), super::Error> {
    for runtime in &manifest.runtimes {
        let content = manifest
            .contents
            .iter()
            .find(|content| content.id == runtime.content_id)
            .ok_or(super::Error::Invalid("runtime content"))?;
        let metadata =
            std::fs::symlink_metadata(root.join(&content.path)).map_err(|_| super::Error::Io("runtime observation"))?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(super::Error::Invalid("runtime file type"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            if runtime.kind == "bounded_process" && metadata.permissions().mode() & EXECUTABLE_MODE_MASK == 0 {
                return Err(super::Error::Invalid("runtime executable mode"));
            }
        }
    }
    Ok(())
}

pub(super) fn validate_path_no_symlinks(path: &std::path::Path, expect_dir: bool) -> Result<(), super::Error> {
    if !path.is_absolute() {
        return Err(super::Error::Invalid("pack path must be absolute"));
    }
    let Some(raw) = path.to_str() else {
        return Err(super::Error::Invalid("pack path encoding"));
    };
    if !crate::operation::runtime::is_clean_absolute_path(raw) {
        return Err(super::Error::Invalid("pack path must be clean without traversal or control characters"));
    }
    let components: Vec<_> = path.components().collect();
    let mut prefix = std::path::PathBuf::new();
    for (index, component) in components.iter().enumerate() {
        prefix.push(component.as_os_str());
        let metadata = std::fs::symlink_metadata(&prefix).map_err(|_| super::Error::Io("pack path observation"))?;
        if metadata.file_type().is_symlink() {
            return Err(super::Error::Invalid("pack path contains symlink"));
        }
        let is_last = index + 1 == components.len();
        if is_last {
            if expect_dir && !metadata.is_dir() {
                return Err(super::Error::Invalid("pack path is not a directory"));
            }
            if !expect_dir && !metadata.is_file() {
                return Err(super::Error::Invalid("pack path is not a regular file"));
            }
        } else if !metadata.is_dir() {
            return Err(super::Error::Invalid("pack ancestor path is not a directory"));
        }
    }
    let canonical = std::fs::canonicalize(path).map_err(|_| super::Error::Io("pack path canonicalization"))?;
    if canonical != path {
        return Err(super::Error::Invalid("pack path is not canonical"));
    }
    Ok(())
}

fn validate_root(root: &std::path::Path) -> Result<(), super::Error> {
    validate_path_no_symlinks(root, true)
}

fn validate_relative_path_no_symlinks_against(
    base_dir: &std::path::Path,
    path: &std::path::Path,
) -> Result<std::path::PathBuf, super::Error> {
    let mut cursor =
        std::fs::canonicalize(base_dir).map_err(|_| super::Error::Io("pack working directory canonicalization"))?;
    let components: Vec<_> = path
        .components()
        .filter(|component| !matches!(component, std::path::Component::CurDir))
        .collect();
    if components.is_empty() {
        return Err(super::Error::Invalid("pack content file"));
    }
    for (index, component) in components.iter().enumerate() {
        match component {
            std::path::Component::Normal(segment) => {
                cursor.push(segment);
            }
            _ => {
                return Err(super::Error::Invalid(
                    "pack path must be clean without traversal or control characters",
                ));
            }
        }
        let metadata =
            std::fs::symlink_metadata(&cursor).map_err(|_| super::Error::Io("pack content observation"))?;
        if metadata.file_type().is_symlink() {
            return Err(super::Error::Invalid("pack path contains symlink"));
        }
        let is_last = index + 1 == components.len();
        if is_last {
            if !metadata.is_file() {
                return Err(super::Error::Invalid("pack content file"));
            }
        } else if !metadata.is_dir() {
            return Err(super::Error::Invalid("pack ancestor path is not a directory"));
        }
    }
    let canonical = std::fs::canonicalize(&cursor).map_err(|_| super::Error::Io("pack path canonicalization"))?;
    if canonical != cursor {
        return Err(super::Error::Invalid("pack path is not canonical"));
    }
    Ok(cursor)
}

fn validate_relative_path_no_symlinks(path: &std::path::Path) -> Result<std::path::PathBuf, super::Error> {
    let cwd = std::env::current_dir().map_err(|_| super::Error::Io("pack working directory observation"))?;
    validate_relative_path_no_symlinks_against(&cwd, path)
}

pub(super) fn read_bounded_regular(path: &std::path::Path, maximum_bytes: u64) -> Result<Vec<u8>, super::Error> {
    let resolved_path = if path.is_absolute() {
        validate_path_no_symlinks(path, false)?;
        path.to_path_buf()
    } else {
        validate_relative_path_no_symlinks(path)?
    };
    let mut open_options = std::fs::OpenOptions::new();
    open_options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        open_options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = open_options.open(&resolved_path).map_err(|_| super::Error::Io("pack content open"))?;
    let metadata = file.metadata().map_err(|_| super::Error::Io("pack content observation"))?;
    if !metadata.is_file() || metadata.len() > maximum_bytes {
        return Err(super::Error::Invalid("pack content file"));
    }
    let initial = usize::try_from(metadata.len()).unwrap_or(READ_BUFFER_BYTES).min(READ_BUFFER_BYTES);
    let mut bytes = Vec::with_capacity(initial);
    file.take(maximum_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| super::Error::Io("pack content read"))?;
    if u64::try_from(bytes.len()).map_err(|_| super::Error::Invalid("pack content length"))? > maximum_bytes {
        return Err(super::Error::Invalid("pack content bound"));
    }
    Ok(bytes)
}

fn collect_files(root: &std::path::Path) -> Result<std::collections::BTreeSet<String>, super::Error> {
    let mut files = std::collections::BTreeSet::new();
    let mut pending = vec![std::path::PathBuf::new()];
    let mut observed_entries = 0usize;
    while let Some(relative) = pending.pop() {
        let directory = root.join(&relative);
        for entry in std::fs::read_dir(directory).map_err(|_| super::Error::Io("pack directory read"))? {
            observed_entries = observed_entries.saturating_add(1);
            if observed_entries > MAXIMUM_TREE_ENTRIES {
                return Err(super::Error::Invalid("pack tree bound"));
            }
            let entry = entry.map_err(|_| super::Error::Io("pack directory entry"))?;
            let name = entry.file_name();
            let next = relative.join(name);
            let next_text = next.to_str().ok_or(super::Error::Invalid("pack path encoding"))?.replace('\\', "/");
            super::validation::validate_safe_relative_path(&next_text)?;
            let metadata =
                std::fs::symlink_metadata(entry.path()).map_err(|_| super::Error::Io("pack entry observation"))?;
            if metadata.file_type().is_symlink() {
                return Err(super::Error::Invalid("pack symlink"));
            }
            if metadata.is_dir() {
                pending.push(next);
            } else if metadata.is_file() {
                files.insert(next_text);
            } else {
                return Err(super::Error::Invalid("pack file kind"));
            }
        }
    }
    Ok(files)
}

#[cfg(all(test, unix))]
mod support_tests {
    use super::*;

    #[test]
    fn relative_path_validation_rejects_symlinked_intermediate_directory_and_traversal() {
        let root = tempfile::tempdir().expect("tempdir");
        let canonical_root = std::fs::canonicalize(root.path()).expect("canonical root");
        let real_dir = canonical_root.join("real_dir");
        std::fs::create_dir(&real_dir).expect("create real_dir");
        let target_file = real_dir.join("pack.lock.json");
        std::fs::write(&target_file, "{}").expect("write file");
        let link_dir = canonical_root.join("link_dir");
        std::os::unix::fs::symlink(&real_dir, &link_dir).expect("create dir symlink");

        let ok = validate_relative_path_no_symlinks_against(
            &canonical_root,
            std::path::Path::new("real_dir/pack.lock.json"),
        );
        assert_eq!(ok.expect("clean relative path allowed"), target_file);

        let via_symlink = validate_relative_path_no_symlinks_against(
            &canonical_root,
            std::path::Path::new("link_dir/pack.lock.json"),
        );
        assert!(via_symlink.is_err(), "symlinked intermediate directory must be rejected");

        let traversal = validate_relative_path_no_symlinks_against(
            &real_dir,
            std::path::Path::new("../real_dir/pack.lock.json"),
        );
        assert!(traversal.is_err(), "parent traversal must be rejected");
    }
}
