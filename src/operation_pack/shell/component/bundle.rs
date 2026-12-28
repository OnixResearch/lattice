//! Exact typed Mantle bundle remeasurement; runtime authority remains separate.
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;

use cap_fs_ext::DirExt;
use cap_fs_ext::FollowSymlinks;
use cap_fs_ext::OpenOptionsFollowExt;
use cap_fs_ext::OpenOptionsSyncExt;
use cap_std::fs::OpenOptions;
use mantle_wasm_consumer_verifier::CONSUMER_VERIFIER_NON_CLAIMS;
use mantle_wasm_consumer_verifier::ConsumerLayer;
use mantle_wasm_consumer_verifier::ConsumerMemberStatus;
use mantle_wasm_consumer_verifier::ConsumerRoot;
use mantle_wasm_consumer_verifier::ConsumerVerificationStatus;
use mantle_wasm_consumer_verifier::MaterializationBundle;

use crate::operation_pack::Error;
use crate::operation_pack::model;
use crate::operation_pack::wasm;

const MAXIMUM_SOURCE_TREE_DEPTH: usize = 64;
const MAXIMUM_SOURCE_TREE_ENTRIES: usize = 10_000;
const SOURCE_TREE_READ_BUFFER_BYTES: usize = 65_536;

pub(super) struct VerifiedBundle {
    pub component_bytes: Vec<u8>,
    pub component_identity: String,
    pub wit_identity: String,
    pub bundle_content_identity: String,
    pub canonical_bundle_identity: String,
}

pub(super) fn verify(
    request: &super::super::execution::Request<'_>,
    runtime: &model::RuntimeArtifact,
    descriptor: &wasm::Descriptor,
) -> Result<VerifiedBundle, Error> {
    let root =
        crate::capability::open_root_path(request.pack_root).map_err(|_| Error::Io("component capability root"))?;
    let candidate = &request.admitted.candidate;
    let component_bytes = super::verification::read_content(&root, candidate, &runtime.content_id)?;
    let wit_bytes = super::verification::read_content(&root, candidate, &descriptor.wit_content_id)?;
    if wit_bytes != wasm::FIRST_WORLD_WIT.as_bytes() {
        return Err(Error::Invalid("first component WIT world"));
    }
    let bundle_bytes = super::verification::read_content(&root, candidate, &descriptor.bundle_content_id)?;
    if bundle_bytes.len() > model::MAXIMUM_MANIFEST_BYTES as usize {
        return Err(Error::Invalid("component bundle document bound"));
    }
    let bundle: MaterializationBundle =
        serde_json::from_slice(&bundle_bytes).map_err(|_| Error::Invalid("component bundle schema"))?;
    let declared = mantle_wasm_consumer_verifier::facade::declared_member_objects(&bundle);
    let verifier = ConsumerRoot::open(request.pack_root).map_err(|_| Error::Invalid("component bundle root"))?;
    let report = verifier
        .verify_bundle(bundle.clone())
        .map_err(|_| Error::Invalid("component bundle verification"))?;
    if report.status != ConsumerVerificationStatus::Verified
        || report.layers_completed != [ConsumerLayer::Structural, ConsumerLayer::Bytes]
        || !report.blockers.is_empty()
        || !report.non_claims.iter().map(String::as_str).eq(CONSUMER_VERIFIER_NON_CLAIMS)
        || report.members.len() != declared.len()
        || report.expected_runtime_profile_blake3.as_deref().map(|digest| format!("b3:{digest}"))
            != Some(descriptor.runtime_profile_identity.clone())
    {
        return Err(Error::Invalid("component bundle verdict"));
    }
    let component_identity = crate::operation_pack::identity::content_identity(&component_bytes);
    let wit_identity = crate::operation_pack::identity::content_identity(&wit_bytes);
    let component_content = content(candidate, &runtime.content_id)?;
    let wit_content = content(candidate, &descriptor.wit_content_id)?;
    let mut component_members = 0_usize;
    let mut wit_members = 0_usize;
    for ((role, object), member) in declared.iter().zip(&report.members) {
        if member.role != *role
            || member.digest_blake3 != object.digest_blake3.to_string()
            || member.size_bytes != object.size_bytes
            || member.status != Some(ConsumerMemberStatus::Matched)
        {
            return Err(Error::Invalid("component bundle member observation"));
        }
        let relative = relative(&object.logical_path)?;
        let identity = format!("b3:{}", member.digest_blake3);
        let admitted = if *role == "source-closure" {
            source_closure_is_declared(&root, relative, &identity, member.size_bytes, &candidate.manifest.contents)?
        } else {
            declared_content(relative, &identity, member.size_bytes, &candidate.manifest.contents)
        };
        if !admitted {
            return Err(Error::Invalid("undeclared component bundle member"));
        }
        if *role == "final-portable" {
            component_members += 1;
            if relative != component_content.path || identity != component_identity {
                return Err(Error::Invalid("component bundle artifact binding"));
            }
        }
        if *role == "wit-input" {
            wit_members += 1;
            if relative != wit_content.path || identity != wit_identity {
                return Err(Error::Invalid("component bundle WIT binding"));
            }
        }
    }
    if component_members != 1 || wit_members != 1 {
        return Err(Error::Invalid("component bundle cohort"));
    }
    let canonical_bundle_identity =
        report.bundle_identity_blake3.ok_or(Error::Invalid("component canonical bundle identity"))?;
    Ok(VerifiedBundle {
        component_bytes,
        component_identity,
        wit_identity,
        bundle_content_identity: crate::operation_pack::identity::content_identity(&bundle_bytes),
        canonical_bundle_identity,
    })
}

fn content<'a>(candidate: &'a model::Candidate, id: &str) -> Result<&'a model::ContentItem, Error> {
    candidate
        .manifest
        .contents
        .iter()
        .find(|content| content.id == id)
        .ok_or(Error::Invalid("component content role"))
}

fn relative(logical: &str) -> Result<&str, Error> {
    let path = logical.strip_prefix('/').ok_or(Error::Invalid("component member path"))?;
    if path.is_empty() || path.split('/').any(|part| part.is_empty() || part == "." || part == "..") {
        return Err(Error::Invalid("component member path"));
    }
    Ok(path)
}

fn declared_content(relative: &str, identity: &str, size_bytes: u64, contents: &[model::ContentItem]) -> bool {
    contents.iter().any(|content| {
        content.path == relative && content.content_identity == identity && content.byte_length == size_bytes
    })
}

fn source_closure_is_declared(
    root: &cap_std::fs::Dir,
    root_relative: &str,
    identity: &str,
    size_bytes: u64,
    contents: &[model::ContentItem],
) -> Result<bool, Error> {
    let (parent, name) = open_source_parent(root, root_relative)?;
    let metadata = parent.symlink_metadata(Path::new(&name)).map_err(|_| Error::Invalid("component source tree"))?;
    if metadata.is_file() {
        return Ok(declared_content(root_relative, identity, size_bytes, contents));
    }
    if !metadata.is_dir() {
        return Ok(false);
    }
    let directory = parent.open_dir_nofollow(Path::new(&name)).map_err(|_| Error::Invalid("component source tree"))?;
    source_tree_directory_is_declared(directory, root_relative, contents, size_bytes)
}

#[cfg(test)]
fn source_tree_is_declared(
    root: &cap_std::fs::Dir,
    root_relative: &str,
    contents: &[model::ContentItem],
    expected_size_bytes: u64,
) -> Result<bool, Error> {
    let (parent, name) = open_source_parent(root, root_relative)?;
    let metadata = parent.symlink_metadata(Path::new(&name)).map_err(|_| Error::Invalid("component source tree"))?;
    if !metadata.is_dir() {
        return Ok(false);
    }
    let directory = parent.open_dir_nofollow(Path::new(&name)).map_err(|_| Error::Invalid("component source tree"))?;
    source_tree_directory_is_declared(directory, root_relative, contents, expected_size_bytes)
}

fn source_tree_directory_is_declared(
    directory: cap_std::fs::Dir,
    root_relative: &str,
    contents: &[model::ContentItem],
    expected_size_bytes: u64,
) -> Result<bool, Error> {
    let prefix = format!("{root_relative}/");
    let mut expected = BTreeMap::new();
    for content in contents {
        let Some(relative) = content.path.strip_prefix(&prefix) else {
            continue;
        };
        if !safe_source_relative(relative) || expected.insert(relative, content).is_some() {
            return Ok(false);
        }
    }
    let mut directories = vec![(String::new(), directory, 0_usize)];
    let mut seen = BTreeSet::new();
    let mut entry_count = 0_usize;
    let mut total_bytes = 0_u64;
    while let Some((relative_dir, directory, depth)) = directories.pop() {
        for entry in directory.entries().map_err(|_| Error::Invalid("component source tree"))? {
            let entry = entry.map_err(|_| Error::Invalid("component source tree"))?;
            entry_count = entry_count.checked_add(1).ok_or(Error::Invalid("component source tree"))?;
            if entry_count > MAXIMUM_SOURCE_TREE_ENTRIES {
                return Ok(false);
            }
            let name = entry.file_name().into_string().map_err(|_| Error::Invalid("component source tree"))?;
            if !safe_source_component(&name) {
                return Ok(false);
            }
            let relative = if relative_dir.is_empty() {
                name.clone()
            } else {
                format!("{relative_dir}/{name}")
            };
            if prefix.len().saturating_add(relative.len()) > model::MAXIMUM_PATH_BYTES {
                return Ok(false);
            }
            let file_type = entry.file_type().map_err(|_| Error::Invalid("component source tree"))?;
            if file_type.is_symlink() {
                return Ok(false);
            }
            if file_type.is_dir() {
                if depth >= MAXIMUM_SOURCE_TREE_DEPTH {
                    return Ok(false);
                }
                let child = directory
                    .open_dir_nofollow(Path::new(&name))
                    .map_err(|_| Error::Invalid("component source tree"))?;
                directories.push((relative, child, depth + 1));
            } else if file_type.is_file() {
                let Some(content) = expected.get(relative.as_str()) else {
                    return Ok(false);
                };
                if !seen.insert(relative) {
                    return Ok(false);
                }
                let mut options = OpenOptions::new();
                options.read(true).follow(FollowSymlinks::No);
                options.nonblock(true);
                let mut file = directory
                    .open_with(Path::new(&name), &options)
                    .map_err(|_| Error::Invalid("component source tree"))?;
                let metadata = file.metadata().map_err(|_| Error::Invalid("component source tree"))?;
                if !metadata.is_file() || metadata.len() != content.byte_length {
                    return Ok(false);
                }
                if hash_source_file(&mut file, content.byte_length)? != content.content_identity {
                    return Ok(false);
                }
                total_bytes =
                    total_bytes.checked_add(content.byte_length).ok_or(Error::Invalid("component source tree"))?;
            } else {
                return Ok(false);
            }
        }
    }
    Ok(seen.len() == expected.len() && total_bytes == expected_size_bytes)
}

fn open_source_parent(root: &cap_std::fs::Dir, relative: &str) -> Result<(cap_std::fs::Dir, String), Error> {
    let mut components = relative.split('/');
    let name = components.next_back().ok_or(Error::Invalid("component source tree"))?;
    if !safe_source_component(name) {
        return Err(Error::Invalid("component source tree"));
    }
    let mut directory = root.try_clone().map_err(|_| Error::Invalid("component source tree"))?;
    for component in components {
        if !safe_source_component(component) {
            return Err(Error::Invalid("component source tree"));
        }
        directory = directory
            .open_dir_nofollow(Path::new(component))
            .map_err(|_| Error::Invalid("component source tree"))?;
    }
    Ok((directory, name.to_owned()))
}

fn safe_source_relative(relative: &str) -> bool {
    !relative.is_empty() && !relative.split('/').any(|part| !safe_source_component(part))
}

fn safe_source_component(component: &str) -> bool {
    !component.is_empty() && component != "." && component != ".." && !component.contains('/')
}

fn hash_source_file(file: &mut cap_std::fs::File, expected_bytes: u64) -> Result<String, Error> {
    let mut hasher = blake3::Hasher::new();
    let mut remaining = expected_bytes;
    let mut buffer = [0_u8; SOURCE_TREE_READ_BUFFER_BYTES];
    while remaining > 0 {
        let limit = usize::try_from(remaining.min(SOURCE_TREE_READ_BUFFER_BYTES as u64))
            .map_err(|_| Error::Invalid("component source tree"))?;
        let count = file.read(&mut buffer[..limit]).map_err(|_| Error::Invalid("component source tree"))?;
        if count == 0 {
            return Err(Error::Invalid("component source tree file length"));
        }
        hasher.update(&buffer[..count]);
        remaining -= count as u64;
    }
    let mut extra = [0_u8; 1];
    if file.read(&mut extra).map_err(|_| Error::Invalid("component source tree"))? != 0 {
        return Err(Error::Invalid("component source tree file length"));
    }
    Ok(format!("b3:{}", hasher.finalize().to_hex()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operation_pack::model::ContentRole;

    fn declared(path: &str, bytes: &[u8]) -> model::ContentItem {
        model::ContentItem {
            id: path.to_string(),
            role: ContentRole::AnalyzerAsset,
            path: path.to_string(),
            content_identity: crate::operation_pack::identity::content_identity(bytes),
            byte_length: bytes.len() as u64,
            media_class: "fixture".to_string(),
        }
    }

    #[test]
    fn source_tree_requires_exact_declared_file_inventory() {
        let temp = tempfile::tempdir().expect("temporary root");
        let source = temp.path().join("source");
        std::fs::create_dir_all(source.join("nested")).expect("source directories");
        std::fs::write(source.join("lib.rs"), b"hello").expect("source file");
        std::fs::write(source.join("nested/mod.rs"), b"nested").expect("nested source file");
        let root = crate::capability::open_root_path(temp.path()).expect("capability root");
        let contents = vec![
            declared("source/lib.rs", b"hello"),
            declared("source/nested/mod.rs", b"nested"),
        ];

        assert!(source_tree_is_declared(&root, "source", &contents, 11).expect("matching source tree"));

        std::fs::write(source.join("extra.rs"), b"extra").expect("extra source file");
        assert!(!source_tree_is_declared(&root, "source", &contents, 11).expect("extra source file rejected"));
    }

    #[test]
    fn source_tree_rejects_missing_drifted_and_unreferenced_trees() {
        let temp = tempfile::tempdir().expect("temporary root");
        let source = temp.path().join("source");
        std::fs::create_dir_all(&source).expect("source directory");
        let root = crate::capability::open_root_path(temp.path()).expect("capability root");
        let contents = vec![declared("source/lib.rs", b"hello")];

        assert!(!source_tree_is_declared(&root, "source", &contents, 5).expect("missing file rejected"));
        std::fs::write(source.join("lib.rs"), b"world").expect("drifted source file");
        assert!(!source_tree_is_declared(&root, "source", &contents, 5).expect("drifted file rejected"));

        let empty = tempfile::tempdir().expect("empty tree root");
        std::fs::create_dir(empty.path().join("source")).expect("empty source directory");
        let empty_root = crate::capability::open_root_path(empty.path()).expect("empty capability root");
        assert!(source_tree_is_declared(&empty_root, "source", &[], 0).expect("empty declared tree"));
        std::fs::write(empty.path().join("source/extra.rs"), b"extra").expect("undeclared extra file");
        assert!(!source_tree_is_declared(&empty_root, "source", &[], 0).expect("undeclared extra rejected"));
    }

    #[test]
    fn source_tree_rejects_file_closure_for_directory_declarations() {
        let temp = tempfile::tempdir().expect("temporary root");
        std::fs::write(temp.path().join("source"), b"not a directory").expect("file closure");
        let root = crate::capability::open_root_path(temp.path()).expect("capability root");
        let contents = vec![declared("source/lib.rs", b"hello")];

        assert!(!source_tree_is_declared(&root, "source", &contents, 5).expect("file is not a source tree"));
        assert!(
            !source_closure_is_declared(
                &root,
                "source",
                &crate::operation_pack::identity::content_identity(b"not a directory"),
                15,
                &contents,
            )
            .expect("file closure does not satisfy a directory declaration")
        );
    }

    #[cfg(unix)]
    #[test]
    fn source_tree_rejects_symlink_members() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().expect("temporary root");
        std::fs::create_dir(temp.path().join("source")).expect("source directory");
        std::fs::write(temp.path().join("outside"), b"hello").expect("outside file");
        symlink(temp.path().join("outside"), temp.path().join("source/lib.rs")).expect("symlink member");
        let root = crate::capability::open_root_path(temp.path()).expect("capability root");
        let contents = vec![declared("source/lib.rs", b"hello")];

        assert!(!source_tree_is_declared(&root, "source", &contents, 5).expect("symlink member rejected"));
    }
}
