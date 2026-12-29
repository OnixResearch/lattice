#!/usr/bin/env -S CARGO_TARGET_DIR=/tmp/lattice-sync-animus-target nix shell "github:nix-community/fenix?rev=092bd452904e749efa39907aa4a20a42678ac31e#minimal.toolchain" nixpkgs#gcc nixpkgs#clang nixpkgs#mold nixpkgs#b3sum -c cargo -q -Zscript

use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::ExitCode;

const EXPECTED_ARGUMENT_COUNT: usize = 3;
const SOURCE_ARGUMENT_INDEX: usize = 1;
const DESTINATION_ARGUMENT_INDEX: usize = 2;
// r[impl lattice.agent_revisions.attachments.vendor]
// r[impl lattice.credentials.animus_secret_providers.dependency]
// r[impl lattice.credentials.animus_secret_providers.dependency.scenario.accepted]
const EXPECTED_REVISION: &str = "fe01725fbb3466cc42803ab11cd6d99bf73ec9d3";
// BLAKE3 of `git -c tar.umask=0000 archive --format=tar` at the exact revision.
const SOURCE_ARCHIVE_BLAKE3: &str = "4bebc3cc42dc8969b58abbd76f0a002465e35f5339c19f2e9cda84a3090a3a35";
const HOST_CONTROL_REVISION: &str = "64a40743d8a7f821d381dbfa0418d26844b15c06";
const GIT_PROGRAM: &str = "git";
const FAILURE_EXIT_CODE: u8 = 1;
const README_FILE_NAME: &str = "README.md";
const LICENSE_DIRECTORY_NAME: &str = "LICENSES";
const CONFIG_DIRECTORY_NAME: &str = "config";
const POLICY_DIRECTORY_NAME: &str = "policy";
const CARGO_MANIFEST_FILE_NAME: &str = "Cargo.toml";
const SOURCE_METADATA_FILE_NAME: &str = "source.ncl";
const FILE_MANIFEST_NAME: &str = "UPSTREAM-FILES.b3";
const CRATES_DIRECTORY_NAME: &str = "crates";
const ANIMUS_ADAPTERS_CRATE_NAME: &str = "animus-adapters";
const SECRET_SPEC_CRATE_NAME: &str = "animus-std-secretspec";
const SECRET_SPEC_LICENSE: &str = "license = \"AGPL-3.0-or-later\"";
const BOUNDED_EXEC_SOURCE_DEPENDENCY: &str = r#"bounded-exec = { git = "ssh://git@github.com/OnixResearch/bounded-exec.git", rev = "29dac88ecded94457572db3fdfaaaab95fa91525" }"#;
const BOUNDED_EXEC_ANONYMOUS_DEPENDENCY: &str = r#"bounded-exec = { git = "https://git.onix.computer/z2CpqLFpdP36fZXYUK5ZNWxMibpCo.git", rev = "29dac88ecded94457572db3fdfaaaab95fa91525" }"#;
const HOST_CONTROL_DIRECTORY_NAME: &str = "host-control";
const HOST_CONTROL_SOURCE_FILE_NAME: &str = "SOURCE";
const HOST_CONTROL_CORE_MANIFEST: &str = "crates/host-control-core/Cargo.toml";
const HOST_CONTROL_NORMALIZATION_MARKER: &str = "normalized-manifest: crates/host-control-core/Cargo.toml";
const HOST_CONTROL_CRATE_EDITION: &str = "edition = \"2021\"";
const HOST_CONTROL_CRATE_LICENSE: &str = "license = \"MIT OR Apache-2.0\"";
const HOST_CONTROL_CRATE_RUST_VERSION: &str = "rust-version = \"1.85\"";
const HOST_CONTROL_CRATE_VERSION: &str = "version = \"0.1.0\"";
const HOST_CONTROL_LINT_BLOCK: &str = r#"[lints.rust]
unsafe_code = "forbid"
missing_docs = "deny"

[lints.clippy]
all = { level = "deny", priority = -1 }
pedantic = { level = "deny", priority = -1 }
module_name_repetitions = "allow"
"#;
const HOST_CONTROL_SOURCE_DEPENDENCY: &str = r#"host-control-core = { git = "ssh://git@github.com/OnixResearch/host-control.git", rev = "e359ccb80a52efb860307278510fa5297ac970ed" }"#;
const HOST_CONTROL_PATH_DEPENDENCY: &str =
    r#"host-control-core = { path = "../../../host-control/crates/host-control-core" }"#;
const CRATE_EDITION: &str = "edition = \"2024\"";
const CRATE_LICENSE: &str = "license = \"MIT OR Apache-2.0\"";
const CRATE_README: &str = "readme = \"../../README.md\"";
const CRATE_RUST_VERSION: &str = "rust-version = \"1.85\"";
const CRATE_VERSION: &str = "version = \"0.1.0\"";
const WORKSPACE_LINT_BLOCK: &str = "[lints]\nworkspace = true\n";
const EXPLICIT_LINT_BLOCK: &str = r#"[lints.rust]
missing_docs = "deny"
unsafe_code = "forbid"
unexpected_cfgs = { level = "warn", check-cfg = ['cfg(animus_octet)'] }

[lints.clippy]
all = { level = "deny", priority = -1 }
module_name_repetitions = { level = "allow", priority = 1 }
pedantic = { level = "deny", priority = -1 }
undocumented_unsafe_blocks = "deny"
"#;
const STAGING_PREFIX: &str = ".animus-sync-stage";
const WORKTREE_PREFIX: &str = "lattice-animus-sync-worktree";
const REQUIRED_CRATES: &[&str] = &[
    "animus-adapter-atif",
    "animus-adapter-change-request",
    "animus-adapter-continual",
    "animus-adapter-daemon",
    "animus-adapter-eval",
    "animus-adapter-maintenance",
    "animus-adapter-observability",
    "animus-adapter-rlm-kernel",
    "animus-adapter-safe",
    "animus-adapters",
    "animus-core",
    "animus-eval-core",
    "animus-frozen-policy",
    "animus-router",
    "animus-runtime",
    "animus-session-core",
    "animus-std-secretspec",
    "animus-steel",
];

const NORMALIZED_WORKSPACE_MANIFEST: &str = r#"[workspace]
members = [
  "crates/animus-adapter-atif",
  "crates/animus-adapter-change-request",
  "crates/animus-adapter-continual",
  "crates/animus-adapter-daemon",
  "crates/animus-adapter-eval",
  "crates/animus-adapter-maintenance",
  "crates/animus-adapter-observability",
  "crates/animus-adapter-rlm-kernel",
  "crates/animus-adapter-safe",
  "crates/animus-adapters",
  "crates/animus-core",
  "crates/animus-eval-core",
  "crates/animus-frozen-policy",
  "crates/animus-router",
  "crates/animus-runtime",
  "crates/animus-session-core",
  "crates/animus-std-secretspec",
  "crates/animus-steel",
]
default-members = [
  "crates/animus-adapter-atif",
  "crates/animus-adapter-change-request",
  "crates/animus-adapter-continual",
  "crates/animus-adapter-daemon",
  "crates/animus-adapter-eval",
  "crates/animus-adapter-maintenance",
  "crates/animus-adapter-observability",
  "crates/animus-adapter-rlm-kernel",
  "crates/animus-adapter-safe",
  "crates/animus-adapters",
  "crates/animus-core",
  "crates/animus-eval-core",
  "crates/animus-frozen-policy",
  "crates/animus-router",
  "crates/animus-runtime",
  "crates/animus-session-core",
  "crates/animus-std-secretspec",
  "crates/animus-steel",
]
resolver = "2"

[workspace.package]
edition = "2024"
license = "MIT OR Apache-2.0"
readme = "README.md"
rust-version = "1.85"
version = "0.1.0"

[workspace.lints.rust]
missing_docs = "deny"
unsafe_code = "forbid"
unexpected_cfgs = { level = "warn", check-cfg = ['cfg(animus_octet)'] }

[workspace.lints.clippy]
all = { level = "deny", priority = -1 }
module_name_repetitions = { level = "allow", priority = 1 }
pedantic = { level = "deny", priority = -1 }
undocumented_unsafe_blocks = "deny"
"#;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(FAILURE_EXIT_CODE)
        }
    }
}

fn run() -> Result<(), String> {
    let arguments: Vec<String> = std::env::args().collect();
    let (source_root, destination_root) = parse_arguments(&arguments)?;
    verify_revision_exists(&source_root)?;
    let process_id = std::process::id();
    let worktree_root = std::env::temp_dir().join(format!("{WORKTREE_PREFIX}-{process_id}"));
    let destination_parent = destination_root
        .parent()
        .ok_or_else(|| "Animus destination must have a parent directory".to_string())?;
    let staging_root = destination_parent.join(format!("{STAGING_PREFIX}-{process_id}"));
    verify_host_control_snapshot(destination_parent)?;
    normalize_host_control_snapshot(destination_parent)?;
    clean_path(&worktree_root)?;
    clean_path(&staging_root)?;
    add_worktree(&source_root, &worktree_root)?;
    let snapshot_result = stage_snapshot(&worktree_root, &staging_root)
        .and_then(|()| replace_destination(&staging_root, &destination_root));
    let remove_result = remove_worktree(&source_root, &worktree_root);
    snapshot_result?;
    remove_result?;
    println!("synced Animus revision {EXPECTED_REVISION} into {}", destination_root.display());
    Ok(())
}

fn parse_arguments(arguments: &[String]) -> Result<(PathBuf, PathBuf), String> {
    if arguments.len() != EXPECTED_ARGUMENT_COUNT {
        return Err("usage: scripts/sync_animus.rs SOURCE_REPOSITORY DESTINATION_DIRECTORY".to_string());
    }
    let source_root = PathBuf::from(&arguments[SOURCE_ARGUMENT_INDEX]);
    let destination_root = PathBuf::from(&arguments[DESTINATION_ARGUMENT_INDEX]);
    if source_root == destination_root {
        return Err("source and destination must differ".to_string());
    }
    Ok((source_root, destination_root))
}

fn verify_revision_exists(source_root: &Path) -> Result<(), String> {
    run_git(source_root, &["cat-file", "-e", &format!("{EXPECTED_REVISION}^{{commit}}")])
}

fn require_non_symlink_file(path: &Path, label: &str) -> Result<(), String> {
    let metadata =
        fs::symlink_metadata(path).map_err(|error| format!("inspect {label} {}: {error}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(format!("{label} must be a non-symlink regular file: {}", path.display()));
    }
    Ok(())
}

fn require_non_symlink_dir(path: &Path, label: &str) -> Result<(), String> {
    let metadata =
        fs::symlink_metadata(path).map_err(|error| format!("inspect {label} {}: {error}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(format!("{label} must be a non-symlink directory: {}", path.display()));
    }
    Ok(())
}

fn verify_host_control_snapshot(destination_parent: &Path) -> Result<(), String> {
    let host_control_root = destination_parent.join(HOST_CONTROL_DIRECTORY_NAME);
    require_non_symlink_dir(&host_control_root, "Host Control snapshot root")?;
    let source_path = host_control_root.join(HOST_CONTROL_SOURCE_FILE_NAME);
    require_non_symlink_file(&source_path, "Host Control source identity")?;
    let source = fs::read_to_string(&source_path)
        .map_err(|error| format!("read Host Control source identity {}: {error}", source_path.display()))?;
    let expected_revision = format!("revision: {HOST_CONTROL_REVISION}");
    if !source.lines().any(|line| line == expected_revision) {
        return Err(format!("Host Control snapshot must use revision {HOST_CONTROL_REVISION}"));
    }
    let manifest = host_control_root.join(HOST_CONTROL_CORE_MANIFEST);
    require_non_symlink_file(&manifest, "Host Control core manifest")?;
    Ok(())
}

fn normalize_host_control_snapshot(destination_parent: &Path) -> Result<(), String> {
    let host_control_root = destination_parent.join(HOST_CONTROL_DIRECTORY_NAME);
    require_non_symlink_dir(&host_control_root, "Host Control snapshot root")?;
    let manifest_path = host_control_root.join(HOST_CONTROL_CORE_MANIFEST);
    require_non_symlink_file(&manifest_path, "Host Control manifest")?;
    let source = fs::read_to_string(&manifest_path)
        .map_err(|error| format!("read Host Control manifest {}: {error}", manifest_path.display()))?;
    let normalized = normalize_host_control_manifest(&source)?;
    require_non_symlink_file(&manifest_path, "Host Control manifest")?;
    fs::write(&manifest_path, normalized)
        .map_err(|error| format!("write Host Control manifest {}: {error}", manifest_path.display()))?;

    let source_path = host_control_root.join(HOST_CONTROL_SOURCE_FILE_NAME);
    require_non_symlink_file(&source_path, "Host Control source identity")?;
    let mut identity = fs::read_to_string(&source_path)
        .map_err(|error| format!("read Host Control source identity {}: {error}", source_path.display()))?;
    if !identity.lines().any(|line| line == HOST_CONTROL_NORMALIZATION_MARKER) {
        identity.push_str(HOST_CONTROL_NORMALIZATION_MARKER);
        identity.push('\n');
        require_non_symlink_file(&source_path, "Host Control source identity")?;
        fs::write(&source_path, identity)
            .map_err(|error| format!("write Host Control source identity {}: {error}", source_path.display()))?;
    }
    Ok(())
}

fn normalize_host_control_manifest(source: &str) -> Result<String, String> {
    let workspace_replacements = [
        ("edition.workspace = true", HOST_CONTROL_CRATE_EDITION),
        ("license.workspace = true", HOST_CONTROL_CRATE_LICENSE),
        ("rust-version.workspace = true", HOST_CONTROL_CRATE_RUST_VERSION),
        ("version.workspace = true", HOST_CONTROL_CRATE_VERSION),
        (WORKSPACE_LINT_BLOCK, HOST_CONTROL_LINT_BLOCK),
    ];
    let explicit_values = [
        HOST_CONTROL_CRATE_EDITION,
        HOST_CONTROL_CRATE_LICENSE,
        HOST_CONTROL_CRATE_RUST_VERSION,
        HOST_CONTROL_CRATE_VERSION,
        HOST_CONTROL_LINT_BLOCK,
    ];
    let has_explicit_values = explicit_values.iter().all(|explicit_value| source.matches(explicit_value).count() == 1);
    if has_explicit_values
        && !workspace_replacements.iter().any(|(workspace_value, _)| source.contains(workspace_value))
    {
        return Ok(source.to_string());
    }
    let mut normalized = source.to_string();
    for (workspace_value, explicit_value) in workspace_replacements {
        if normalized.matches(workspace_value).count() != 1 {
            return Err("Host Control manifest does not match the reviewed workspace or normalized shape".to_string());
        }
        normalized = normalized.replacen(workspace_value, explicit_value, 1);
    }
    Ok(normalized)
}

fn add_worktree(source_root: &Path, worktree_root: &Path) -> Result<(), String> {
    let worktree = worktree_root.to_str().ok_or_else(|| "Animus worktree path is not UTF-8".to_string())?;
    run_git(source_root, &["worktree", "add", "--detach", "--force", worktree, EXPECTED_REVISION])
}

fn remove_worktree(source_root: &Path, worktree_root: &Path) -> Result<(), String> {
    let worktree = worktree_root.to_str().ok_or_else(|| "Animus worktree path is not UTF-8".to_string())?;
    run_git(source_root, &["worktree", "remove", "--force", worktree])
}

fn run_git(source_root: &Path, arguments: &[&str]) -> Result<(), String> {
    let output = Command::new(GIT_PROGRAM)
        .args(arguments)
        .current_dir(source_root)
        .output()
        .map_err(|error| format!("run git in {}: {error}", source_root.display()))?;
    if !output.status.success() {
        return Err(format!("git {} failed: {}", arguments.join(" "), String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(())
}

fn stage_snapshot(worktree_root: &Path, staging_root: &Path) -> Result<(), String> {
    fs::create_dir_all(staging_root).map_err(|error| format!("create {}: {error}", staging_root.display()))?;
    copy_file(&worktree_root.join(README_FILE_NAME), &staging_root.join(README_FILE_NAME))?;
    for directory_name in [LICENSE_DIRECTORY_NAME, CONFIG_DIRECTORY_NAME, POLICY_DIRECTORY_NAME] {
        copy_directory(&worktree_root.join(directory_name), &staging_root.join(directory_name))?;
    }
    let staging_crates = staging_root.join(CRATES_DIRECTORY_NAME);
    fs::create_dir_all(&staging_crates).map_err(|error| format!("create {}: {error}", staging_crates.display()))?;
    for crate_name in REQUIRED_CRATES {
        let staging_crate = staging_crates.join(crate_name);
        copy_directory(&worktree_root.join(CRATES_DIRECTORY_NAME).join(crate_name), &staging_crate)?;
        normalize_copied_manifest(crate_name, &staging_crate.join(CARGO_MANIFEST_FILE_NAME))?;
    }
    fs::write(staging_root.join(CARGO_MANIFEST_FILE_NAME), NORMALIZED_WORKSPACE_MANIFEST)
        .map_err(|error| format!("write normalized Animus workspace manifest: {error}"))?;
    fs::write(staging_root.join(SOURCE_METADATA_FILE_NAME), source_metadata())
        .map_err(|error| format!("write Animus source metadata: {error}"))?;
    write_file_manifest(staging_root)?;
    Ok(())
}

fn write_file_manifest(root: &Path) -> Result<(), String> {
    let mut files = Vec::new();
    collect_inventory_files(root, root, &mut files)?;
    files.sort();
    let mut manifest = String::new();
    for relative in files {
        if relative == FILE_MANIFEST_NAME {
            continue;
        }
        let path = root.join(&relative);
        let output = Command::new("b3sum")
            .arg("--no-names")
            .arg(&path)
            .output()
            .map_err(|error| format!("hash Animus snapshot file {}: {error}", path.display()))?;
        if !output.status.success() {
            return Err(format!("b3sum failed for {}: {}", path.display(), String::from_utf8_lossy(&output.stderr)));
        }
        let digest = String::from_utf8(output.stdout)
            .map_err(|_| format!("b3sum output for {} is not UTF-8", path.display()))?
            .trim()
            .to_string();
        if digest.len() != 64 || !digest.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(format!("b3sum returned invalid digest for {}", path.display()));
        }
        manifest.push_str(&digest);
        manifest.push_str("  ./");
        manifest.push_str(&relative);
        manifest.push('\n');
    }
    fs::write(root.join(FILE_MANIFEST_NAME), manifest).map_err(|error| format!("write Animus file inventory: {error}"))
}

fn collect_inventory_files(root: &Path, directory: &Path, files: &mut Vec<String>) -> Result<(), String> {
    for entry in fs::read_dir(directory).map_err(|error| format!("read {}: {error}", directory.display()))? {
        let entry = entry.map_err(|error| format!("read directory entry: {error}"))?;
        let path = entry.path();
        let relative = path
            .strip_prefix(root)
            .map_err(|error| format!("Animus inventory relative path: {error}"))?
            .to_str()
            .ok_or_else(|| format!("Animus inventory path is not UTF-8: {}", path.display()))?
            .replace('\\', "/");
        let metadata = fs::symlink_metadata(&path).map_err(|error| format!("inspect {}: {error}", path.display()))?;
        if metadata.file_type().is_symlink() {
            return Err(format!("refusing symlinked Animus snapshot entry: {}", path.display()));
        }
        if metadata.is_dir() {
            collect_inventory_files(root, &path, files)?;
        } else if metadata.is_file() {
            files.push(relative);
        } else {
            return Err(format!("unsupported Animus snapshot entry: {}", path.display()));
        }
    }
    Ok(())
}

fn normalize_copied_manifest(crate_name: &str, manifest_path: &Path) -> Result<(), String> {
    let source =
        fs::read_to_string(manifest_path).map_err(|error| format!("read {}: {error}", manifest_path.display()))?;
    let normalized = normalize_manifest(crate_name, &source)?;
    fs::write(manifest_path, normalized).map_err(|error| format!("write {}: {error}", manifest_path.display()))
}

fn normalize_manifest(crate_name: &str, source: &str) -> Result<String, String> {
    let replacements = [
        ("edition.workspace = true", CRATE_EDITION),
        ("license.workspace = true", CRATE_LICENSE),
        ("readme.workspace = true", CRATE_README),
        ("rust-version.workspace = true", CRATE_RUST_VERSION),
        ("version.workspace = true", CRATE_VERSION),
        (WORKSPACE_LINT_BLOCK, EXPLICIT_LINT_BLOCK),
    ];
    let mut normalized = source.to_string();
    for (workspace_value, explicit_value) in replacements {
        if crate_name == SECRET_SPEC_CRATE_NAME && workspace_value == "license.workspace = true" {
            if normalized.contains(workspace_value) || normalized.matches(SECRET_SPEC_LICENSE).count() != 1 {
                return Err("SecretSpec host must retain its explicit AGPL-3.0-or-later license".to_string());
            }
            continue;
        }
        if normalized.matches(workspace_value).count() != 1 {
            return Err(format!("expected one manifest field {workspace_value:?}"));
        }
        normalized = normalized.replacen(workspace_value, explicit_value, 1);
    }
    if crate_name == ANIMUS_ADAPTERS_CRATE_NAME {
        if normalized.matches(HOST_CONTROL_SOURCE_DEPENDENCY).count() != 1 {
            return Err("Animus adapters must contain one exact Host Control dependency".to_string());
        }
        normalized = normalized.replacen(HOST_CONTROL_SOURCE_DEPENDENCY, HOST_CONTROL_PATH_DEPENDENCY, 1);
    } else if normalized.contains(HOST_CONTROL_SOURCE_DEPENDENCY) {
        return Err(format!("unexpected Host Control dependency in {crate_name}"));
    }
    if crate_name == SECRET_SPEC_CRATE_NAME {
        if normalized.matches(BOUNDED_EXEC_SOURCE_DEPENDENCY).count() != 1 {
            return Err("SecretSpec host must contain one exact reviewed Bounded Exec dependency".to_string());
        }
        normalized = normalized.replacen(BOUNDED_EXEC_SOURCE_DEPENDENCY, BOUNDED_EXEC_ANONYMOUS_DEPENDENCY, 1);
    }
    Ok(normalized)
}

fn replace_destination(staging_root: &Path, destination_root: &Path) -> Result<(), String> {
    match fs::symlink_metadata(destination_root) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(format!("refusing to replace symlink or non-directory {}", destination_root.display()));
            }
            fs::remove_dir_all(destination_root)
                .map_err(|error| format!("remove {}: {error}", destination_root.display()))?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("inspect {}: {error}", destination_root.display())),
    }
    fs::rename(staging_root, destination_root).map_err(|error| {
        format!(
            "move staged Animus snapshot from {} to {}: {error}",
            staging_root.display(),
            destination_root.display()
        )
    })
}

fn clean_path(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || metadata.is_file() {
                fs::remove_file(path).map_err(|error| format!("remove {}: {error}", path.display()))
            } else if metadata.is_dir() {
                fs::remove_dir_all(path).map_err(|error| format!("remove {}: {error}", path.display()))
            } else {
                Err(format!("unsupported path type: {}", path.display()))
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("inspect {}: {error}", path.display())),
    }
}

fn copy_directory(source: &Path, destination: &Path) -> Result<(), String> {
    require_non_symlink_dir(source, "snapshot directory")?;
    fs::create_dir_all(destination).map_err(|error| format!("create {}: {error}", destination.display()))?;
    let entries = fs::read_dir(source).map_err(|error| format!("read {}: {error}", source.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("read directory entry: {error}"))?;
        let source_path = entry.path();
        let destination_path = destination.join(entry.file_name());
        let file_type = entry.file_type().map_err(|error| format!("read file type: {error}"))?;
        if file_type.is_dir() {
            copy_directory(&source_path, &destination_path)?;
        } else if file_type.is_file() {
            copy_file(&source_path, &destination_path)?;
        } else {
            return Err(format!("unsupported snapshot entry {}", source_path.display()));
        }
    }
    Ok(())
}

fn copy_file(source: &Path, destination: &Path) -> Result<(), String> {
    require_non_symlink_file(source, "snapshot file")?;
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("create {}: {error}", parent.display()))?;
    }
    fs::copy(source, destination)
        .map(|_bytes_copied| ())
        .map_err(|error| format!("copy {} to {}: {error}", source.display(), destination.display()))
}

fn source_metadata() -> String {
    let crate_rows = REQUIRED_CRATES
        .iter()
        .map(|crate_name| format!("    \"{crate_name}\","))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        r#"let Source = {{
  repository | String,
  revision | String,
  source_archive_blake3 | String,
  source_archive_format | String,
  source_archive_tar_umask | String,
  host_control_revision | String,
  crates | Array String,
  normalized_workspace_manifest | Bool,
  normalized_crate_manifests | Bool,
  host_control_path_dependency | Bool,
  includes_compile_time_assets | Bool,
  secretspec_version | String,
  secretspec_revision | String,
  secretspec_license | String,
  secretspec_host_license | String,
  secretspec_default_features | Bool,
  secretspec_features | Array String,
  bounded_exec_revision | String,
  bounded_exec_license | String,
  bounded_exec_transport_normalized | Bool,
}} in
{{
  repository = "ssh://git@github.com/OnixResearch/animus.git",
  revision = "{EXPECTED_REVISION}",
  source_archive_blake3 = "{SOURCE_ARCHIVE_BLAKE3}",
  source_archive_format = "git-tar",
  source_archive_tar_umask = "0000",
  host_control_revision = "{HOST_CONTROL_REVISION}",
  crates = [
{crate_rows}
  ],
  normalized_workspace_manifest = true,
  normalized_crate_manifests = true,
  host_control_path_dependency = true,
  includes_compile_time_assets = true,
  secretspec_version = "0.17.0",
  secretspec_revision = "a8794e46ec9664a0e1a3869cc3105d0853937e48",
  secretspec_license = "Apache-2.0",
  secretspec_host_license = "AGPL-3.0-or-later",
  secretspec_default_features = false,
  secretspec_features = ["sops"],
  bounded_exec_revision = "29dac88ecded94457572db3fdfaaaab95fa91525",
  bounded_exec_license = "AGPL-3.0-or-later",
  bounded_exec_transport_normalized = true,
}} | Source
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace_manifest(extra_dependency: &str) -> String {
        format!(
            "[package]\nedition.workspace = true\nlicense.workspace = true\nreadme.workspace = true\nrust-version.workspace = true\nversion.workspace = true\n\n[lints]\nworkspace = true\n\n[dependencies]\n{extra_dependency}\n"
        )
    }

    #[test]
    fn normalization_rejects_missing_or_misplaced_host_control_dependencies() {
        let missing = workspace_manifest("");
        assert!(normalize_manifest(ANIMUS_ADAPTERS_CRATE_NAME, &missing).is_err());

        let misplaced = workspace_manifest(HOST_CONTROL_SOURCE_DEPENDENCY);
        assert!(normalize_manifest("animus-core", &misplaced).is_err());
    }

    #[test]
    fn host_control_normalization_is_reproducible() {
        let source = "[package]\nname = \"host-control-core\"\nedition.workspace = true\nlicense.workspace = true\nrust-version.workspace = true\nversion.workspace = true\n\n[lints]\nworkspace = true\n";
        let normalized = normalize_host_control_manifest(source).expect("normalize Host Control manifest");

        assert_eq!(normalize_host_control_manifest(&normalized), Ok(normalized));
    }

    #[test]
    fn host_control_normalization_rejects_an_unknown_manifest_shape() {
        assert!(normalize_host_control_manifest("[package]\nname = \"host-control-core\"\n").is_err());
    }
}
