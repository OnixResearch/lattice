//! Staged-index shadow worktree (`--staged-sandbox` / `LATTICE_STAGED_WORKTREE=1`).
//!
//! Materializes and incrementally syncs a persistent, lock-protected shadow worktree at
//! `<git-dir>/lattice-precommit-worktree` matching the exact staged index tree `T`
//! (`git write-tree`). Unstaged edits in the developer's working tree never enter the
//! shadow directory, so nodes executed in the shadow worktree verify the exact staged tree
//! cleanly (`node_is_dirty = false`, `worktree_clean = true`).

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

/// Per-node environment variable opting a shell node into staged-index shadow worktree execution.
pub const PRE_COMMIT_STAGED_WORKTREE_ENV: &str = "LATTICE_STAGED_WORKTREE";

/// Environment variable set on shadow-executed shell nodes pointing to the real repository root.
pub const PRE_COMMIT_REAL_REPO_ROOT_ENV: &str = "LATTICE_REAL_REPO_ROOT";

/// Internal environment variable carrying the shadow worktree directory path.
pub const PRE_COMMIT_SHADOW_DIR_ENV: &str = "LATTICE_SHADOW_WORKTREE_DIR";

const SHADOW_DIR_NAME: &str = "lattice-precommit-worktree";
const SHADOW_LOCK_NAME: &str = "lattice-precommit-worktree.lock";
const SHADOW_TREE_OID_FILE: &str = ".lattice-shadow-tree-oid";
const SHADOW_MANIFEST_FILE: &str = ".lattice-shadow-manifest";

/// Persistent, lock-guarded shadow worktree synchronized to an exact staged git tree OID.
pub struct StagedShadowWorktree {
    shadow_dir: PathBuf,
    git_dir: PathBuf,
    git_index_file: PathBuf,
    tree_oid: String,
    reused: bool,
    _lock_file: File,
}

impl StagedShadowWorktree {
    /// Synchronize `<git-dir>/lattice-precommit-worktree` to the staged index `tree_oid`.
    ///
    /// Acquires an OS-level advisory lock at `<git-dir>/lattice-precommit-worktree.lock` and holds
    /// it until this guard is dropped.
    pub fn sync(
        repo_root: &Path,
        tree_oid: &str,
        git_env: &BTreeMap<String, String>,
    ) -> Result<Self, String> {
        let git_dir = resolve_git_dir(repo_root, git_env)?;
        let git_index_file = resolve_git_index_file(repo_root, git_env)?;
        let shadow_dir = resolve_git_path(repo_root, git_env, SHADOW_DIR_NAME)?;
        let lock_path = resolve_git_path(repo_root, git_env, SHADOW_LOCK_NAME)?;

        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                format!("failed to create shadow lock parent dir {}: {error}", parent.display())
            })?;
        }
        let lock_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|error| format!("failed to open shadow lock {}: {error}", lock_path.display()))?;
        lock_file
            .lock()
            .map_err(|error| format!("failed to acquire shadow worktree lock {}: {error}", lock_path.display()))?;

        fs::create_dir_all(&shadow_dir).map_err(|error| {
            format!("failed to create shadow worktree dir {}: {error}", shadow_dir.display())
        })?;

        let oid_marker_path = shadow_dir.join(SHADOW_TREE_OID_FILE);
        let manifest_path = shadow_dir.join(SHADOW_MANIFEST_FILE);

        // Fast path: shadow directory already matches exact staged `tree_oid`.
        if let Ok(existing_oid) = fs::read_to_string(&oid_marker_path)
            && existing_oid.trim() == tree_oid
            && manifest_path.is_file()
        {
            return Ok(Self {
                shadow_dir,
                git_dir,
                git_index_file,
                tree_oid: tree_oid.to_owned(),
                reused: true,
                _lock_file: lock_file,
            });
        }

        // Remove stale marker before mutating so an interrupted sync never masquerades as valid.
        let _ = fs::remove_file(&oid_marker_path);

        let staged_entries = list_staged_index_entries(repo_root, git_env)?;
        let previous_manifest = read_manifest(&manifest_path);

        // 1. Prune tracked files removed from the staged index.
        if let Some(prev) = &previous_manifest {
            for old_path in prev.keys() {
                if !staged_entries.contains_key(old_path) {
                    prune_shadow_file(&shadow_dir, old_path)?;
                }
            }
        } else {
            // No prior manifest: wipe existing shadow entries except `target` and `.lattice-shadow-*`.
            clean_untracked_shadow_root(&shadow_dir)?;
        }

        // 2. Determine which paths need checkout (new, changed mode/oid, or missing on disk).
        let mut to_checkout: Vec<&str> = Vec::new();
        for (rel_path, entry) in &staged_entries {
            if !is_safe_shadow_rel_path(rel_path) {
                continue;
            }
            let target_path = shadow_dir.join(rel_path);
            let unchanged = previous_manifest
                .as_ref()
                .and_then(|prev| prev.get(rel_path))
                .is_some_and(|old_entry| old_entry == entry)
                && fs::symlink_metadata(&target_path).is_ok();
            if !unchanged {
                // Remove existing conflicting entry (e.g. symlink/file/dir type change) before checkout.
                remove_existing_path_if_present(&target_path)?;
                to_checkout.push(rel_path.as_str());
            }
        }

        // 3. Stream required paths into `git checkout-index -f --prefix=<shadow>/ --stdin -z`.
        if !to_checkout.is_empty() {
            checkout_index_paths(repo_root, git_env, &shadow_dir, &to_checkout)?;
        }

        // 4. Persist manifest and tree OID marker atomically.
        write_manifest_atomic(&manifest_path, &staged_entries)?;
        write_text_atomic(&oid_marker_path, &format!("{tree_oid}\n"))?;

        Ok(Self {
            shadow_dir,
            git_dir,
            git_index_file,
            tree_oid: tree_oid.to_owned(),
            reused: false,
            _lock_file: lock_file,
        })
    }

    /// Path to the persistent shadow worktree directory.
    #[must_use]
    pub fn shadow_dir(&self) -> &Path {
        &self.shadow_dir
    }

    /// Absolute path to the repository's real git directory (`GIT_DIR`).
    #[must_use]
    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    /// Absolute path to the repository's active git index file (`GIT_INDEX_FILE`).
    #[must_use]
    pub fn git_index_file(&self) -> &Path {
        &self.git_index_file
    }

    /// The exact staged tree OID materialized in this shadow worktree.
    #[must_use]
    pub fn tree_oid(&self) -> &str {
        &self.tree_oid
    }

    /// Whether synchronization hit the `<2ms` tree-OID fast path without checking out files.
    #[must_use]
    pub fn reused(&self) -> bool {
        self.reused
    }

    /// Returns true if a shell node's env explicitly opts into staged shadow worktree execution
    /// via `LATTICE_STAGED_WORKTREE=1` (or `true`).
    #[must_use]
    pub fn node_requests_shadow(env: &std::collections::HashMap<String, String>) -> bool {
        env.get(PRE_COMMIT_STAGED_WORKTREE_ENV).is_some_and(|raw| {
            let trimmed = raw.trim();
            trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
        })
    }

    /// Rebase a node's optional `cwd` onto this shadow worktree.
    #[must_use]
    pub fn rebase_node_cwd(&self, repo_root: &Path, configured_cwd: Option<&str>) -> String {
        let Some(raw) = configured_cwd.map(str::trim).filter(|s| !s.is_empty()) else {
            return self.shadow_dir.display().to_string();
        };
        let path = Path::new(raw);
        if !path.is_absolute() {
            return self.shadow_dir.join(path).display().to_string();
        }
        if let Ok(rel) = path.strip_prefix(repo_root) {
            return if rel.as_os_str().is_empty() {
                self.shadow_dir.display().to_string()
            } else {
                self.shadow_dir.join(rel).display().to_string()
            };
        }
        raw.to_owned()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StageIndexEntry {
    mode: String,
    oid: String,
}

fn apply_git_env(cmd: &mut Command, git_env: &BTreeMap<String, String>) {
    for (k, v) in git_env {
        cmd.env(k, v);
    }
}

fn resolve_git_path(
    repo_root: &Path,
    git_env: &BTreeMap<String, String>,
    subpath: &str,
) -> Result<PathBuf, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo_root).args(["rev-parse", "--git-path", subpath]);
    apply_git_env(&mut cmd, git_env);
    let out = cmd
        .output()
        .map_err(|error| format!("failed to run git rev-parse --git-path {subpath}: {error}"))?;
    if !out.status.success() {
        return Err(format!(
            "git rev-parse --git-path {subpath} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let rel = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let path = PathBuf::from(rel);
    Ok(if path.is_absolute() { path } else { repo_root.join(path) })
}

fn resolve_git_dir(repo_root: &Path, git_env: &BTreeMap<String, String>) -> Result<PathBuf, String> {
    if let Some(explicit) = git_env.get("GIT_DIR").filter(|v| !v.is_empty()) {
        let path = PathBuf::from(explicit);
        return Ok(if path.is_absolute() { path } else { repo_root.join(path) });
    }
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo_root).args(["rev-parse", "--git-dir"]);
    apply_git_env(&mut cmd, git_env);
    let out = cmd
        .output()
        .map_err(|error| format!("failed to resolve git-dir: {error}"))?;
    if !out.status.success() {
        return Err(format!(
            "git rev-parse --git-dir failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let path = PathBuf::from(raw);
    Ok(if path.is_absolute() { path } else { repo_root.join(path) })
}

fn resolve_git_index_file(
    repo_root: &Path,
    git_env: &BTreeMap<String, String>,
) -> Result<PathBuf, String> {
    if let Some(explicit) = git_env.get("GIT_INDEX_FILE").filter(|v| !v.is_empty()) {
        let path = PathBuf::from(explicit);
        return Ok(if path.is_absolute() { path } else { repo_root.join(path) });
    }
    if let Some(env_val) = std::env::var_os("GIT_INDEX_FILE").filter(|v| !v.is_empty()) {
        let path = PathBuf::from(env_val);
        return Ok(if path.is_absolute() { path } else { repo_root.join(path) });
    }
    resolve_git_path(repo_root, git_env, "index")
}

fn list_staged_index_entries(
    repo_root: &Path,
    git_env: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, StageIndexEntry>, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo_root).args(["ls-files", "--stage", "-z"]);
    apply_git_env(&mut cmd, git_env);
    let out = cmd
        .output()
        .map_err(|error| format!("failed to run git ls-files --stage -z: {error}"))?;
    if !out.status.success() {
        return Err(format!(
            "git ls-files --stage -z failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    parse_ls_files_stage_z(&out.stdout)
}

fn parse_ls_files_stage_z(bytes: &[u8]) -> Result<BTreeMap<String, StageIndexEntry>, String> {
    let mut entries = BTreeMap::new();
    for record in bytes.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(tab_pos) = record.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let meta = std::str::from_utf8(&record[..tab_pos])
            .map_err(|_| "git ls-files --stage metadata is not valid UTF-8".to_owned())?;
        let path = std::str::from_utf8(&record[tab_pos + 1..])
            .map_err(|_| "git ls-files --stage path is not valid UTF-8".to_owned())?;
        let mut fields = meta.split_whitespace();
        let Some(mode) = fields.next() else {
            continue;
        };
        let Some(oid) = fields.next() else {
            continue;
        };
        let stage = fields.next().unwrap_or("0");
        // Skip submodule gitlinks (mode 160000) and conflict stages > 0.
        if mode == "160000" || stage != "0" {
            continue;
        }
        entries.insert(
            path.to_owned(),
            StageIndexEntry {
                mode: mode.to_owned(),
                oid: oid.to_owned(),
            },
        );
    }
    Ok(entries)
}

fn is_safe_shadow_rel_path(rel_path: &str) -> bool {
    if rel_path.is_empty()
        || rel_path.starts_with(".lattice-shadow-")
        || rel_path == "target"
        || rel_path.starts_with("target/")
    {
        return false;
    }
    let path = Path::new(rel_path);
    if path.is_absolute() {
        return false;
    }
    path.components()
        .all(|c| matches!(c, Component::Normal(_)))
}

fn remove_existing_path_if_present(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_dir() {
                fs::remove_dir_all(path)
                    .map_err(|error| format!("failed to remove directory {}: {error}", path.display()))?;
            } else {
                fs::remove_file(path)
                    .map_err(|error| format!("failed to remove file {}: {error}", path.display()))?;
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("failed to stat {}: {error}", path.display())),
    }
}

fn prune_shadow_file(shadow_dir: &Path, rel_path: &str) -> Result<(), String> {
    if !is_safe_shadow_rel_path(rel_path) {
        return Ok(());
    }
    let full = shadow_dir.join(rel_path);
    remove_existing_path_if_present(&full)?;
    let mut parent = full.parent();
    while let Some(dir) = parent {
        if dir == shadow_dir || !dir.starts_with(shadow_dir) {
            break;
        }
        match fs::remove_dir(dir) {
            Ok(()) => parent = dir.parent(),
            Err(_) => break,
        }
    }
    Ok(())
}

fn clean_untracked_shadow_root(shadow_dir: &Path) -> Result<(), String> {
    let entries = fs::read_dir(shadow_dir)
        .map_err(|error| format!("failed to read shadow worktree dir {}: {error}", shadow_dir.display()))?;
    for entry_res in entries {
        let entry = entry_res
            .map_err(|error| format!("failed to read entry in {}: {error}", shadow_dir.display()))?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == "target" || name_str.starts_with(".lattice-shadow-") {
            continue;
        }
        remove_existing_path_if_present(&entry.path())?;
    }
    Ok(())
}

fn checkout_index_paths(
    repo_root: &Path,
    git_env: &BTreeMap<String, String>,
    shadow_dir: &Path,
    paths: &[&str],
) -> Result<(), String> {
    let mut prefix = shadow_dir.as_os_str().to_os_string();
    prefix.push("/");

    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(repo_root)
        .arg("checkout-index")
        .arg("--force")
        .arg("--prefix")
        .arg(&prefix)
        .arg("--stdin")
        .arg("-z")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    apply_git_env(&mut cmd, git_env);

    let mut child = cmd
        .spawn()
        .map_err(|error| format!("failed to spawn git checkout-index for shadow worktree: {error}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        // Ensure parent directories are clean if a former file became a directory prefix.
        let mut parent_dirs: BTreeSet<&Path> = BTreeSet::new();
        for rel in paths {
            let mut p = Path::new(rel).parent();
            while let Some(dir) = p {
                if dir.as_os_str().is_empty() || !parent_dirs.insert(dir) {
                    break;
                }
                let full_dir = shadow_dir.join(dir);
                if let Ok(meta) = fs::symlink_metadata(&full_dir)
                    && !meta.file_type().is_dir()
                {
                    let _ = fs::remove_file(&full_dir);
                }
                p = dir.parent();
            }
            stdin
                .write_all(rel.as_bytes())
                .and_then(|()| stdin.write_all(&[0]))
                .map_err(|error| format!("failed to stream paths to git checkout-index: {error}"))?;
        }
    }
    let out = child
        .wait_with_output()
        .map_err(|error| format!("failed to wait for git checkout-index: {error}"))?;
    if !out.status.success() {
        return Err(format!(
            "git checkout-index for shadow worktree failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

fn read_manifest(path: &Path) -> Option<BTreeMap<String, StageIndexEntry>> {
    let bytes = fs::read(path).ok()?;
    let mut map = BTreeMap::new();
    for record in bytes.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let tab = record.iter().position(|&b| b == b'\t')?;
        let meta = std::str::from_utf8(&record[..tab]).ok()?;
        let rel = std::str::from_utf8(&record[tab + 1..]).ok()?;
        let (mode, oid) = meta.split_once(' ')?;
        map.insert(
            rel.to_owned(),
            StageIndexEntry {
                mode: mode.to_owned(),
                oid: oid.to_owned(),
            },
        );
    }
    Some(map)
}

fn write_manifest_atomic(
    path: &Path,
    entries: &BTreeMap<String, StageIndexEntry>,
) -> Result<(), String> {
    let mut buf = Vec::with_capacity(entries.len() * 64);
    for (rel, entry) in entries {
        buf.extend_from_slice(entry.mode.as_bytes());
        buf.push(b' ');
        buf.extend_from_slice(entry.oid.as_bytes());
        buf.push(b'\t');
        buf.extend_from_slice(rel.as_bytes());
        buf.push(0);
    }
    write_bytes_atomic(path, &buf)
}

fn write_text_atomic(path: &Path, text: &str) -> Result<(), String> {
    write_bytes_atomic(path, text.as_bytes())
}

fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        ".{}.tmp.{}.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("shadow"),
        std::process::id(),
        seq
    );
    let tmp_path = path.with_file_name(tmp_name);
    fs::write(&tmp_path, bytes)
        .map_err(|error| format!("failed to write {}: {error}", tmp_path.display()))?;
    fs::rename(&tmp_path, path)
        .map_err(|error| format!("failed to rename {} to {}: {error}", tmp_path.display(), path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(repo: &Path, args: &[&str]) -> String {
        let mut cmd = Command::new("git");
        for key in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_COMMON_DIR",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        ] {
            cmd.env_remove(key);
        }
        let out = cmd
            .arg("-C")
            .arg(repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Shadow Test")
            .env("GIT_AUTHOR_EMAIL", "shadow@example.com")
            .env("GIT_COMMITTER_NAME", "Shadow Test")
            .env("GIT_COMMITTER_EMAIL", "shadow@example.com")
            .output()
            .expect("git command");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    #[test]
    fn shadow_worktree_syncs_reuses_fast_path_and_prunes_deleted_files() {
        let temp = tempfile::tempdir().expect("tempdir");
        let repo = temp.path();
        git(repo, &["init", "-q"]);

        fs::create_dir_all(repo.join("src")).expect("mkdir src");
        fs::write(repo.join("src/lib.rs"), "pub fn ok() -> i32 { 42 }\n").expect("write lib");
        fs::write(repo.join("src/old.rs"), "pub fn old() {}\n").expect("write old");
        git(repo, &["add", "src/lib.rs", "src/old.rs"]);

        // Write broken unstaged working-tree edits — shadow MUST NOT see them.
        fs::write(repo.join("src/lib.rs"), "BROKEN UNSTAGED SYNTAX [[[").expect("corrupt worktree");

        let tree_oid_1 = git(repo, &["write-tree"]);
        let empty_env = BTreeMap::new();

        // 1. Initial sync materializes staged content only.
        {
            let shadow = StagedShadowWorktree::sync(repo, &tree_oid_1, &empty_env).expect("initial sync");
            assert!(!shadow.reused(), "first sync should checkout");
            assert_eq!(
                fs::read_to_string(shadow.shadow_dir().join("src/lib.rs")).expect("read shadow lib"),
                "pub fn ok() -> i32 { 42 }\n"
            );
            assert!(shadow.shadow_dir().join("src/old.rs").is_file());
            // Create a synthetic target/ file inside shadow and ensure sync preserves it.
            fs::create_dir_all(shadow.shadow_dir().join("target")).expect("mkdir target");
            fs::write(shadow.shadow_dir().join("target/keep.txt"), "keep").expect("write target keep");
        }

        // 2. Second sync on same tree_oid hits fast path (`reused == true`).
        {
            let shadow = StagedShadowWorktree::sync(repo, &tree_oid_1, &empty_env).expect("fast sync");
            assert!(shadow.reused(), "same tree_oid must hit fast path");
        }

        // 3. Delete src/old.rs from staged index, update src/lib.rs, re-sync -> prunes old.rs and preserves target/.
        git(repo, &["rm", "-q", "-f", "src/old.rs"]);
        fs::write(repo.join("src/lib.rs"), "pub fn ok() -> i32 { 99 }\n").expect("update lib");
        git(repo, &["add", "src/lib.rs"]);
        fs::write(repo.join("src/lib.rs"), "STILL BROKEN UNSTAGED").expect("corrupt again");
        let tree_oid_2 = git(repo, &["write-tree"]);
        assert_ne!(tree_oid_1, tree_oid_2);

        {
            let shadow = StagedShadowWorktree::sync(repo, &tree_oid_2, &empty_env).expect("incremental sync");
            assert!(!shadow.reused(), "new tree_oid must sync");
            assert_eq!(
                fs::read_to_string(shadow.shadow_dir().join("src/lib.rs")).expect("read updated lib"),
                "pub fn ok() -> i32 { 99 }\n"
            );
            assert!(
                !shadow.shadow_dir().join("src/old.rs").exists(),
                "deleted staged file must be pruned from shadow"
            );
            assert!(
                shadow.shadow_dir().join("target/keep.txt").is_file(),
                "target/ must never be deleted by shadow sync"
            );
        }

        // Working tree remains untouched.
        assert_eq!(
            fs::read_to_string(repo.join("src/lib.rs")).expect("read worktree"),
            "STILL BROKEN UNSTAGED"
        );
    }

    #[test]
    fn node_requests_shadow_parses_truthy_env_values() {
        let mut env = std::collections::HashMap::new();
        assert!(!StagedShadowWorktree::node_requests_shadow(&env));
        env.insert(PRE_COMMIT_STAGED_WORKTREE_ENV.to_owned(), "0".to_owned());
        assert!(!StagedShadowWorktree::node_requests_shadow(&env));
        env.insert(PRE_COMMIT_STAGED_WORKTREE_ENV.to_owned(), "1".to_owned());
        assert!(StagedShadowWorktree::node_requests_shadow(&env));
        env.insert(PRE_COMMIT_STAGED_WORKTREE_ENV.to_owned(), "true".to_owned());
        assert!(StagedShadowWorktree::node_requests_shadow(&env));
    }
}
