use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

use super::*;
use crate::engine::workflow::Workflow;
use crate::shift_left::load_workflow_from_nickel_source;

pub(super) fn resolve_repo_root(explicit: Option<&Path>) -> Result<PathBuf, String> {
    let git_env = collect_process_git_env();
    resolve_repo_root_with_env(explicit, &git_env)
}

pub(super) fn resolve_repo_root_with_env(
    explicit: Option<&Path>,
    git_env: &BTreeMap<String, String>,
) -> Result<PathBuf, String> {
    let base = match explicit {
        Some(path) => path.to_path_buf(),
        None => std::env::current_dir().map_err(|error| format!("failed to resolve current directory: {error}"))?,
    };
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(&base).args(["rev-parse", "--show-toplevel"]);
    apply_git_env(&mut cmd, git_env);
    let output = cmd.output().map_err(|error| format!("failed to invoke git: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "not a git repository at {}: {}",
            base.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let trimmed = String::from_utf8(output.stdout)
        .map_err(|error| format!("git rev-parse output is not valid UTF-8: {error}"))?
        .trim()
        .to_owned();
    if trimmed.is_empty() {
        return Err(format!("git rev-parse returned empty root for {}", base.display()));
    }
    Ok(PathBuf::from(trimmed))
}

pub(super) fn resolve_hook_path(repo_root: &Path) -> Result<PathBuf, String> {
    let hooks_path_out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["config", "--get", "core.hooksPath"])
        .output()
        .map_err(|error| format!("failed to query git core.hooksPath: {error}"))?;
    if hooks_path_out.status.success() {
        let configured = String::from_utf8_lossy(&hooks_path_out.stdout).trim().to_owned();
        if !configured.is_empty() {
            let dir = PathBuf::from(&configured);
            let abs_dir = if dir.is_absolute() { dir } else { repo_root.join(dir) };
            return Ok(abs_dir.join("pre-commit"));
        }
    }
    let git_path_out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "--git-path", "hooks/pre-commit"])
        .output()
        .map_err(|error| format!("failed to resolve git hooks path: {error}"))?;
    if !git_path_out.status.success() {
        return Err(format!(
            "git rev-parse --git-path hooks/pre-commit failed: {}",
            String::from_utf8_lossy(&git_path_out.stderr).trim()
        ));
    }
    let rel = String::from_utf8_lossy(&git_path_out.stdout).trim().to_owned();
    let path = PathBuf::from(rel);
    Ok(if path.is_absolute() { path } else { repo_root.join(path) })
}

pub(super) fn posix_shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b':' | b'@'))
    {
        return value.to_owned();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub(super) fn hook_block(args: &PreCommitCommandArgs) -> String {
    let mut parts = vec!["lattice".to_owned(), "pre-commit".to_owned()];
    if args.no_strict {
        parts.push("--no-strict".to_owned());
    }
    for dir in &args.workflow_dirs {
        let cleaned = dir.trim().trim_matches('/');
        if !cleaned.is_empty() {
            parts.push("--workflow-dir".to_owned());
            parts.push(posix_shell_quote(cleaned));
        }
    }
    let cmd = parts.join(" ");
    format!(
        "{HOOK_BEGIN_MARKER}\nif command -v lattice >/dev/null 2>&1; then\n  {cmd} || exit $?\nfi\n{HOOK_END_MARKER}"
    )
}

/// Merge `block` idempotently into `existing` shell script content, placing it before any
/// early-terminating `exec` block or trailing `exit 0` so the hook always executes.
#[must_use]
pub fn merge_hook_content(existing: Option<&str>, block: &str) -> String {
    let Some(content) = existing else {
        return format!("#!/bin/sh\nset -eu\n\n{block}\n");
    };
    if content.trim().is_empty() {
        return format!("#!/bin/sh\nset -eu\n\n{block}\n");
    }

    if let (Some(start), Some(end_marker_start)) = (content.find(HOOK_BEGIN_MARKER), content.find(HOOK_END_MARKER))
        && end_marker_start >= start
    {
        let end = end_marker_start + HOOK_END_MARKER.len();
        let mut out = String::with_capacity(content.len() + block.len());
        out.push_str(&content[..start]);
        out.push_str(block);
        out.push_str(&content[end..]);
        if !out.ends_with('\n') {
            out.push('\n');
        }
        return out;
    }

    let lines: Vec<&str> = content.lines().collect();
    let mut insert_idx: Option<usize> = None;
    let mut i = 0usize;
    while i < lines.len() {
        let trimmed = lines[i].trim_start();
        if trimmed.starts_with('#') {
            i += 1;
            continue;
        }
        if trimmed.starts_with("exec ") {
            insert_idx = Some(i);
            break;
        }
        if trimmed.starts_with("if ") {
            let block_start = i;
            let mut depth = 1usize;
            let mut has_exec = false;
            i += 1;
            while i < lines.len() && depth > 0 {
                let inner = lines[i].trim_start();
                if !inner.starts_with('#') {
                    if inner.starts_with("if ") {
                        depth += 1;
                    } else if inner == "fi" || inner.starts_with("fi ") || inner.starts_with("fi;") {
                        depth -= 1;
                    } else if inner.starts_with("exec ") {
                        has_exec = true;
                    }
                }
                i += 1;
            }
            if has_exec {
                insert_idx = Some(block_start);
                break;
            }
            continue;
        }
        i += 1;
    }

    if insert_idx.is_none() {
        for idx in (0..lines.len()).rev() {
            let trimmed = lines[idx].trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if trimmed == "exit 0" {
                insert_idx = Some(idx);
            }
            break;
        }
    }

    let mut out = String::with_capacity(content.len() + block.len() + 4);
    match insert_idx {
        Some(idx) => {
            for line in &lines[..idx] {
                out.push_str(line);
                out.push('\n');
            }
            if idx > 0 && !lines[idx - 1].trim().is_empty() {
                out.push('\n');
            }
            out.push_str(block);
            out.push_str("\n\n");
            for line in &lines[idx..] {
                out.push_str(line);
                out.push('\n');
            }
        }
        None => {
            out.push_str(content);
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out.push('\n');
            out.push_str(block);
            out.push('\n');
        }
    }
    out
}

pub(super) fn install_hook(repo_root: &Path, args: &PreCommitCommandArgs) -> Result<(), String> {
    let hook_path = resolve_hook_path(repo_root)?;
    if let Some(parent) = hook_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("failed to create hooks directory {}: {error}", parent.display()))?;
    }
    let existing = if hook_path.exists() {
        Some(
            fs::read_to_string(&hook_path)
                .map_err(|error| format!("failed to read {}: {error}", hook_path.display()))?,
        )
    } else {
        None
    };
    let merged = merge_hook_content(existing.as_deref(), &hook_block(args));
    fs::write(&hook_path, merged.as_bytes())
        .map_err(|error| format!("failed to write {}: {error}", hook_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&hook_path)
            .map_err(|error| format!("failed to stat {}: {error}", hook_path.display()))?
            .permissions();
        perms.set_mode(perms.mode() | 0o111);
        fs::set_permissions(&hook_path, perms)
            .map_err(|error| format!("failed to chmod +x {}: {error}", hook_path.display()))?;
    }
    if args.json {
        let payload = PreCommitInstallReport {
            schema: PRE_COMMIT_SCHEMA,
            mode: "install",
            hook_path: hook_path.display().to_string(),
            installed: true,
        };
        let text = serde_json::to_string_pretty(&payload)
            .map_err(|error| format!("failed to serialize install JSON: {error}"))?;
        println!("{text}");
    } else {
        println!("lattice pre-commit: installed hook at {}", hook_path.display());
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StagedDiffEntry {
    pub(super) new_mode: String,
    pub(super) path: String,
}

pub(super) fn parse_raw_diff_z(bytes: &[u8]) -> Result<Vec<StagedDiffEntry>, String> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    let nul_count = bytes.iter().filter(|&&b| b == 0).count();
    let mut tokens = bytes.split(|&b| b == 0).peekable();
    let mut entries = Vec::with_capacity(nul_count / 2);
    while let Some(meta_bytes) = tokens.next() {
        if meta_bytes.is_empty() {
            continue;
        }
        let meta = std::str::from_utf8(meta_bytes)
            .map_err(|_| "git diff --raw metadata header is not valid UTF-8".to_owned())?;
        let trimmed_meta = meta.strip_prefix(':').unwrap_or(meta);
        let mut fields = trimmed_meta.split_whitespace();
        let _old_mode = fields.next().ok_or_else(|| format!("malformed git diff --raw metadata: '{meta}'"))?;
        let new_mode = fields.next().ok_or_else(|| format!("malformed git diff --raw metadata: '{meta}'"))?.to_owned();
        let _old_oid = fields.next();
        let _new_oid = fields.next();
        let status = fields.next().unwrap_or("");
        let path_bytes =
            tokens.next().ok_or_else(|| format!("missing path after git diff --raw metadata: '{meta}'"))?;
        let path = std::str::from_utf8(path_bytes)
            .map_err(|_| format!("staged path is not valid UTF-8: {:?}", String::from_utf8_lossy(path_bytes)))?
            .to_owned();
        entries.push(StagedDiffEntry {
            new_mode: new_mode.clone(),
            path,
        });
        if (status.starts_with('R') || status.starts_with('C'))
            && let Some(dst_bytes) = tokens.next()
            && !dst_bytes.is_empty()
        {
            let dst_path = std::str::from_utf8(dst_bytes)
                .map_err(|_| {
                    format!("staged destination path is not valid UTF-8: {:?}", String::from_utf8_lossy(dst_bytes))
                })?
                .to_owned();
            entries.push(StagedDiffEntry {
                new_mode,
                path: dst_path,
            });
        }
    }
    Ok(entries)
}

pub(super) fn list_staged_entries_with_env(
    repo_root: &Path,
    diff_filter: &str,
    git_env: &BTreeMap<String, String>,
) -> Result<Vec<StagedDiffEntry>, String> {
    let filter_arg = format!("--diff-filter={diff_filter}");
    let mut cmd = Command::new("git");
    cmd.args(["-c", "diff.renames=false"]).arg("-C").arg(repo_root).args([
        "diff",
        "--cached",
        "--raw",
        "-z",
        "--no-renames",
        &filter_arg,
    ]);
    apply_git_env(&mut cmd, git_env);
    let output = cmd.output().map_err(|error| format!("failed to list staged files: {error}"))?;
    if !output.status.success() {
        return Err(format!("git diff --cached failed: {}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    parse_raw_diff_z(&output.stdout)
}

/// List staged files whose blobs exist in the index (Added, Copied, Modified, Type-changed;
/// renames appear as Deleted + Added because `--no-renames` is set), skipping gitlink submodules
/// (mode `160000`) which cannot be read via `git show :<path>`.
pub(super) fn list_staged_blob_files_with_env(
    repo_root: &Path,
    git_env: &BTreeMap<String, String>,
) -> Result<Vec<String>, String> {
    let entries = list_staged_entries_with_env(repo_root, "ACMT", git_env)?;
    Ok(entries.into_iter().filter(|entry| entry.new_mode != "160000").map(|entry| entry.path).collect())
}

/// List all staged file paths for rule classification, including Deleted (`D`), Type-changed (`T`),
/// and both source and destination of renames (`--no-renames`).
pub(super) fn list_staged_classify_files_with_env(
    repo_root: &Path,
    git_env: &BTreeMap<String, String>,
) -> Result<Vec<String>, String> {
    let entries = list_staged_entries_with_env(repo_root, "ACMTD", git_env)?;
    Ok(entries.into_iter().map(|entry| entry.path).collect())
}

pub(super) fn list_indexed_ncl_files_with_env(
    repo_root: &Path,
    git_env: &BTreeMap<String, String>,
) -> Result<Vec<String>, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo_root).args(["ls-files", "-z", "--", "*.ncl"]);
    apply_git_env(&mut cmd, git_env);
    let output = cmd.output().map_err(|error| format!("failed to list indexed Nickel files: {error}"))?;
    if !output.status.success() {
        return Err(format!("git ls-files failed: {}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    parse_nul_paths(&output.stdout)
}

pub(super) fn parse_nul_paths(bytes: &[u8]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for slice in bytes.split(|&b| b == 0) {
        if slice.is_empty() {
            continue;
        }
        let path = std::str::from_utf8(slice)
            .map_err(|_| format!("git path is not valid UTF-8: {:?}", String::from_utf8_lossy(slice)))?;
        out.push(path.to_owned());
    }
    Ok(out)
}

pub(super) fn read_staged_blob_with_env(
    repo_root: &Path,
    rel_path: &str,
    git_env: &BTreeMap<String, String>,
) -> Result<Option<String>, String> {
    let spec = format!(":{rel_path}");
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo_root).args(["show", &spec]);
    apply_git_env(&mut cmd, git_env);
    let output = cmd.output().map_err(|error| format!("failed to read staged blob {rel_path}: {error}"))?;
    if !output.status.success() {
        return Err(format!("git show {spec} failed: {}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(String::from_utf8(output.stdout).ok())
}

pub(super) fn read_tree_blob(repo_root: &Path, tree_oid: &str, rel_path: &str) -> Result<Option<String>, String> {
    let spec = format!("{tree_oid}:{rel_path}");
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["show", &spec])
        .output()
        .map_err(|error| format!("failed to read tree blob {spec}: {error}"))?;
    if !output.status.success() {
        return Ok(None);
    }
    String::from_utf8(output.stdout)
        .map(Some)
        .map_err(|_| format!("workflow {spec} is not valid UTF-8"))
}

pub(super) fn load_workflow_from_tree(repo_root: &Path, tree_oid: &str, rel_path: &str) -> Result<Workflow, String> {
    let Some(src) = read_tree_blob(repo_root, tree_oid, rel_path)? else {
        return Err(format!("workflow '{rel_path}' not found in tree {tree_oid}"));
    };
    if workflow_source_uses_operation_pack(&src) {
        return Err(reject_operation_pack_in_pre_commit(rel_path));
    }
    let workflow = if source_needs_filesystem_context(&src) {
        let snap = materialize_tree_nickel_files(repo_root, tree_oid)?;
        load_snapshot_workflow(repo_root, &snap.path().join(rel_path), rel_path)
    } else {
        load_workflow_from_nickel_source(&src)
    }?;
    if workflow_contains_operation_pack(&workflow) {
        return Err(reject_operation_pack_in_pre_commit(rel_path));
    }
    Ok(workflow)
}

pub(super) struct StagedSnapshotDir {
    path: PathBuf,
}

impl StagedSnapshotDir {
    fn new() -> Result<Self, String> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("lattice-pre-commit-snapshot-{}-{seq}", std::process::id()));
        if let Err(error) = fs::remove_dir_all(&path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(format!("failed to clear stale staged snapshot tempdir {}: {error}", path.display()));
        }
        fs::create_dir_all(&path)
            .map_err(|error| format!("failed to create staged snapshot tempdir {}: {error}", path.display()))?;
        Ok(Self { path })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for StagedSnapshotDir {
    fn drop(&mut self) {
        if let Err(err) = fs::remove_dir_all(&self.path)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(path = %self.path.display(), %err, "failed to clean up staged snapshot dir");
        }
    }
}

pub(super) const INDEX_MATERIALIZE_PATTERNS: &[&str] = &["*.ncl", "*.md", "*.json", "*.toml", "*.yaml", "*.yml"];

pub(super) fn materialize_patterns_with_git_env(
    repo_root: &Path,
    git_index_file: Option<&Path>,
    git_env: &BTreeMap<String, String>,
    patterns: &[&str],
) -> Result<StagedSnapshotDir, String> {
    use std::io::Write as _;
    use std::process::Stdio;

    let tmp = StagedSnapshotDir::new()?;
    let mut list_cmd = Command::new("git");
    list_cmd.arg("-C").arg(repo_root).args(["ls-files", "-z", "--"]).args(patterns);
    apply_git_env(&mut list_cmd, git_env);
    if let Some(idx) = git_index_file {
        list_cmd.env("GIT_INDEX_FILE", idx);
    }
    let list_out = list_cmd
        .output()
        .map_err(|error| format!("failed to enumerate indexed workflow/context files: {error}"))?;
    if !list_out.status.success() {
        return Err(format!("git ls-files failed: {}", String::from_utf8_lossy(&list_out.stderr).trim()));
    }
    if list_out.stdout.is_empty() {
        return Ok(tmp);
    }
    let mut prefix = tmp.path().as_os_str().to_os_string();
    prefix.push("/");
    let mut checkout_cmd = Command::new("git");
    checkout_cmd
        .arg("-C")
        .arg(repo_root)
        .arg("checkout-index")
        .arg("-f")
        .arg("--prefix")
        .arg(&prefix)
        .arg("--stdin")
        .arg("-z")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    apply_git_env(&mut checkout_cmd, git_env);
    if let Some(idx) = git_index_file {
        checkout_cmd.env("GIT_INDEX_FILE", idx);
    }
    let mut child = checkout_cmd
        .spawn()
        .map_err(|error| format!("failed to spawn git checkout-index --stdin -z: {error}"))?;
    let stderr_handle = child.stderr.take().map(|mut stderr_pipe| {
        std::thread::spawn(move || {
            use std::io::Read as _;
            let mut buf = Vec::new();
            if let Err(error) = stderr_pipe.read_to_end(&mut buf) {
                tracing::warn!(%error, "failed to drain git checkout-index stderr");
            }
            buf
        })
    });
    let write_res = if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(&list_out.stdout)
            .map_err(|error| format!("failed to stream staged index paths to git checkout-index: {error}"))
    } else {
        Ok(())
    };
    let status = child.wait().map_err(|error| format!("failed to wait for git checkout-index: {error}"))?;
    let stderr_bytes = stderr_handle.and_then(|h| h.join().ok()).unwrap_or_default();
    write_res?;
    if !status.success() {
        return Err(format!("git checkout-index failed: {}", String::from_utf8_lossy(&stderr_bytes).trim()));
    }
    Ok(tmp)
}

pub(super) fn materialize_index_with_env(
    repo_root: &Path,
    git_index_file: Option<&Path>,
) -> Result<StagedSnapshotDir, String> {
    materialize_patterns_with_git_env(repo_root, git_index_file, &BTreeMap::new(), INDEX_MATERIALIZE_PATTERNS)
}

pub(super) fn materialize_staged_nickel_index_with_env(
    repo_root: &Path,
    git_env: &BTreeMap<String, String>,
) -> Result<StagedSnapshotDir, String> {
    materialize_patterns_with_git_env(repo_root, None, git_env, INDEX_MATERIALIZE_PATTERNS)
}

pub(super) fn materialize_tree_nickel_files(repo_root: &Path, tree_oid: &str) -> Result<StagedSnapshotDir, String> {
    let idx_dir = StagedSnapshotDir::new()?;
    let idx_file = idx_dir.path().join("index");
    let read_out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .env("GIT_INDEX_FILE", &idx_file)
        .args(["read-tree", tree_oid])
        .output()
        .map_err(|error| format!("failed to run git read-tree {tree_oid}: {error}"))?;
    if !read_out.status.success() {
        return Err(format!("git read-tree {tree_oid} failed: {}", String::from_utf8_lossy(&read_out.stderr).trim()));
    }
    materialize_index_with_env(repo_root, Some(&idx_file))
}
