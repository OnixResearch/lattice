//! Sub-50ms semantic diff, swarm claim-fence, commit-msg receipt attestation,
//! and Rust impact-test analysis guards for `lattice pre-commit`.
//!
//! Provides:
//! - [`run_schema_diff`] (`lattice.pre-commit-schema-diff.v1`): detects breaking
//!   JSON Schema mutations against `HEAD:<path>` (removed properties, changed types,
//!   new required entries, removed enum values).
//! - [`run_claim_fence`] (`lattice.pre-commit-claim-fence.v1`): enforces Kiln
//!   claim-scope boundaries across all staged paths, failing closed on out-of-fence edits.
//! - [`run_commit_msg_trailer`]: idempotently appends/updates `Lattice-Receipt:`
//!   attestation trailers from tree-attested pre-commit receipts.
//! - [`run_impact_tests`] (`lattice.pre-commit-impact-tests.v1`): parses staged
//!   Rust unified diffs (`-U0`) to emit deterministic minimal `cargo test` filters.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use clap::Args;
use regex::Regex;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;

use crate::error::Error;
use crate::error::Result;
use crate::pre_commit::PRE_COMMIT_RECEIPT_SCHEMA;
use crate::pre_commit::PreCommitReceipt;

/// Wire schema identifier for `lattice pre-commit schema-diff --json`.
pub const PRE_COMMIT_SCHEMA_DIFF_SCHEMA: &str = "lattice.pre-commit-schema-diff.v1";

/// Wire schema identifier for `lattice pre-commit claim-fence --json`.
pub const PRE_COMMIT_CLAIM_FENCE_SCHEMA: &str = "lattice.pre-commit-claim-fence.v1";

/// Wire schema identifier for `lattice pre-commit impact-tests --json`.
pub const PRE_COMMIT_IMPACT_TESTS_SCHEMA: &str = "lattice.pre-commit-impact-tests.v1";

const RECEIPT_TRAILER_PREFIX: &str = "Lattice-Receipt:";
const GIT_SCISSORS_PREFIX: &str = "# ------------------------ >8 ------------------------";
const GIT_ENV_KEYS: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
];

fn apply_git_env(cmd: &mut Command, git_env: &BTreeMap<String, String>) {
    for key in GIT_ENV_KEYS {
        cmd.env_remove(key);
    }
    for (k, v) in git_env {
        cmd.env(k, v);
    }
}

fn collect_process_git_env() -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for key in GIT_ENV_KEYS {
        if let Ok(val) = std::env::var(key)
            && !val.is_empty()
        {
            env.insert(key.to_owned(), val);
        }
    }
    env
}

fn collect_process_claim_env() -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for key in ["KILN_SESSION_ID", "KILN_CLAIM_SCOPES"] {
        if let Ok(val) = std::env::var(key)
            && !val.is_empty()
        {
            env.insert(key.to_owned(), val);
        }
    }
    env
}

/// CLI arguments for `lattice pre-commit schema-diff`.
#[derive(Debug, Clone, Args)]
pub struct PreCommitSchemaDiffArgs {
    /// Repository directory (defaults to enclosing git worktree root or `.`).
    #[arg(long)]
    pub repo: Option<PathBuf>,

    /// Repo-relative schema path or directory prefix filter (repeatable; defaults to staged `*.schema.json`).
    #[arg(long = "path")]
    pub paths: Vec<String>,

    /// Allow breaking schema changes without failing (exit 0 with warning status).
    #[arg(long)]
    pub allow_breaking: bool,

    /// Emit machine-readable JSON (`lattice.pre-commit-schema-diff.v1`).
    #[arg(long)]
    pub json: bool,
}

/// CLI arguments for `lattice pre-commit claim-fence`.
#[derive(Debug, Clone, Args)]
pub struct PreCommitClaimFenceArgs {
    /// Repository directory (defaults to enclosing git worktree root or `.`).
    #[arg(long)]
    pub repo: Option<PathBuf>,

    /// Explicit Kiln session identifier (defaults to `$KILN_SESSION_ID`).
    #[arg(long)]
    pub session: Option<String>,

    /// Allowed repo-relative path prefix inside the claim fence (repeatable; `.` allows all; defaults to `$KILN_CLAIM_SCOPES`).
    #[arg(long = "scope")]
    pub scopes: Vec<String>,

    /// Emit machine-readable JSON (`lattice.pre-commit-claim-fence.v1`).
    #[arg(long)]
    pub json: bool,
}

/// CLI arguments for `lattice pre-commit commit-msg`.
#[derive(Debug, Clone, Args)]
pub struct PreCommitCommitMsgArgs {
    /// Commit message file path supplied by git's `prepare-commit-msg` hook.
    pub msg_file: PathBuf,

    /// Repository directory (defaults to enclosing git worktree root or `.`).
    #[arg(long)]
    pub repo: Option<PathBuf>,

    /// Persistent store directory containing `receipts/<tree_oid>.json` (defaults to `<git-dir>/lattice-precommit-store`).
    #[arg(long)]
    pub cache_dir: Option<PathBuf>,

    /// Optional shared CAS directory fallback for tree-attested receipts.
    #[arg(long)]
    pub shared_cas: Option<PathBuf>,
}

/// CLI arguments for `lattice pre-commit impact-tests`.
#[derive(Debug, Clone, Args)]
pub struct PreCommitImpactTestsArgs {
    /// Repository directory (defaults to enclosing git worktree root or `.`).
    #[arg(long)]
    pub repo: Option<PathBuf>,

    /// Emit machine-readable JSON (`lattice.pre-commit-impact-tests.v1`).
    #[arg(long)]
    pub json: bool,
}

/// Single JSON Schema diff finding.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SchemaChange {
    pub file: String,
    pub pointer: String,
    pub kind: String,
    pub breaking: bool,
    pub detail: String,
}

/// Structured report for `lattice pre-commit schema-diff --json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SchemaDiffReport {
    pub schema: String,
    pub status: String,
    pub allow_breaking: bool,
    pub checked_files: Vec<String>,
    pub breaking_count: usize,
    pub non_breaking_count: usize,
    pub changes: Vec<SchemaChange>,
}

/// Structured report for `lattice pre-commit claim-fence --json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClaimFenceReport {
    pub schema: String,
    pub status: String,
    pub active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    pub scopes: Vec<String>,
    pub staged_count: usize,
    pub outside_fence: Vec<String>,
    pub passed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Touched Rust module derived from a staged `.rs` path.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct TouchedRustModule {
    pub crate_name: String,
    pub module_path: Option<String>,
    pub file: String,
}

/// Touched Rust function symbol extracted from a staged unified diff.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct TouchedRustFunction {
    pub crate_name: String,
    pub module_path: Option<String>,
    pub file: String,
    pub function: String,
}

/// Touched Rust integration test target under `tests/`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct TouchedIntegrationTest {
    pub crate_name: String,
    pub test_target: String,
    pub file: String,
}

/// Structured report for `lattice pre-commit impact-tests --json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImpactTestsReport {
    pub schema: String,
    pub changed_files: Vec<String>,
    pub touched_crates: Vec<String>,
    pub touched_modules: Vec<TouchedRustModule>,
    pub touched_functions: Vec<TouchedRustFunction>,
    pub integration_tests: Vec<TouchedIntegrationTest>,
    pub module_filters: Vec<String>,
    pub recommended_commands: Vec<String>,
}

/// Inspect staged JSON Schema files against `HEAD:<path>` and fail closed on breaking changes.
pub fn run_schema_diff(args: &PreCommitSchemaDiffArgs) -> Result<i32> {
    let report = evaluate_schema_diff(args)?;
    let failed = report.breaking_count > 0 && !args.allow_breaking;

    if args.json {
        print_json(&report)?;
    } else if failed {
        for change in report.changes.iter().filter(|c| c.breaking) {
            eprintln!(
                "lattice pre-commit schema-diff [FAIL] {} {} [{}]: {}",
                change.file, change.pointer, change.kind, change.detail
            );
        }
    } else {
        println!(
            "lattice pre-commit schema-diff: {} ({} file(s), {} breaking, {} non-breaking)",
            report.status.to_uppercase(),
            report.checked_files.len(),
            report.breaking_count,
            report.non_breaking_count
        );
    }

    Ok(if failed { 1 } else { 0 })
}

/// Programmatic entry point for [`run_schema_diff`].
pub fn evaluate_schema_diff(args: &PreCommitSchemaDiffArgs) -> Result<SchemaDiffReport> {
    let git_env = collect_process_git_env();
    evaluate_schema_diff_with_env(args, &git_env)
}

/// Programmatic entry point for [`run_schema_diff`] using an explicit caller `git_env` map
/// (zero daemon-process `GIT_*` leakage).
pub fn evaluate_schema_diff_with_env(
    args: &PreCommitSchemaDiffArgs,
    git_env: &BTreeMap<String, String>,
) -> Result<SchemaDiffReport> {
    let repo_root = resolve_repo_root_with_env(args.repo.as_deref(), git_env)?;
    let staged = list_staged_paths_with_status_with_env(&repo_root, git_env)?;
    let normalized_filters: Vec<String> = args
        .paths
        .iter()
        .map(|p| normalize_prefix(p))
        .filter(|p| !p.is_empty())
        .collect();

    let mut checked_files = Vec::new();
    let mut changes = Vec::new();

    for (status, rel) in staged {
        if !matches_schema_filter(&rel, &normalized_filters) {
            continue;
        }
        checked_files.push(rel.clone());

        let old_bytes = read_head_blob_with_env(&repo_root, &rel, git_env)?;
        if status == "D" {
            if old_bytes.is_some() {
                changes.push(SchemaChange {
                    file: rel,
                    pointer: "/".to_owned(),
                    kind: "schema_removed".to_owned(),
                    breaking: true,
                    detail: "staged deletion removes existing JSON Schema".to_owned(),
                });
            }
            continue;
        }

        let new_bytes = read_staged_blob_with_env(&repo_root, &rel, git_env)?;
        let new_val: Value = serde_json::from_slice(&new_bytes).map_err(|err| Error::Config {
            message: format!("staged JSON Schema `{rel}` is invalid JSON: {err}"),
        })?;

        let Some(old_raw) = old_bytes else {
            changes.push(SchemaChange {
                file: rel,
                pointer: "/".to_owned(),
                kind: "schema_added".to_owned(),
                breaking: false,
                detail: "new JSON Schema added".to_owned(),
            });
            continue;
        };

        let old_val: Value = match serde_json::from_slice(&old_raw) {
            Ok(v) => v,
            Err(_) => {
                // If HEAD was not valid JSON, do not invent spurious breaking diffs against corrupt history.
                continue;
            }
        };

        changes.extend(diff_json_schemas(&rel, &old_val, &new_val));
    }

    let breaking_count = changes.iter().filter(|c| c.breaking).count();
    let non_breaking_count = changes.len() - breaking_count;
    let status = if breaking_count == 0 {
        "pass"
    } else if args.allow_breaking {
        "warn"
    } else {
        "fail"
    }
    .to_owned();

    Ok(SchemaDiffReport {
        schema: PRE_COMMIT_SCHEMA_DIFF_SCHEMA.to_owned(),
        status,
        allow_breaking: args.allow_breaking,
        checked_files,
        breaking_count,
        non_breaking_count,
        changes,
    })
}

/// Compare two JSON Schema documents (`old` vs `new`) and return deterministic breaking and
/// non-breaking [`SchemaChange`] entries.
#[must_use]
pub fn diff_json_schemas(file: &str, old: &Value, new: &Value) -> Vec<SchemaChange> {
    let mut changes = Vec::new();
    diff_schema_node(file, "", old, new, &mut changes);
    changes
}

fn diff_schema_node(file: &str, ptr: &str, old: &Value, new: &Value, out: &mut Vec<SchemaChange>) {
    let display_ptr = if ptr.is_empty() { "/" } else { ptr };

    // 1. Compare `type` (including Some<->None transitions)
    match (old.get("type"), new.get("type")) {
        (Some(old_ty), Some(new_ty)) => {
            let old_set = normalize_schema_types(old_ty);
            let new_set = normalize_schema_types(new_ty);
            if old_set != new_set {
                out.push(SchemaChange {
                    file: file.to_owned(),
                    pointer: display_ptr.to_owned(),
                    kind: "type_changed".to_owned(),
                    breaking: true,
                    detail: format!(
                        "type changed from {} to {}",
                        format_type_set(&old_set),
                        format_type_set(&new_set)
                    ),
                });
            }
        }
        (None, Some(new_ty)) => {
            let new_set = normalize_schema_types(new_ty);
            out.push(SchemaChange {
                file: file.to_owned(),
                pointer: display_ptr.to_owned(),
                kind: "type_added".to_owned(),
                breaking: true,
                detail: format!("added type restriction {}", format_type_set(&new_set)),
            });
        }
        (Some(old_ty), None) => {
            let old_set = normalize_schema_types(old_ty);
            out.push(SchemaChange {
                file: file.to_owned(),
                pointer: display_ptr.to_owned(),
                kind: "type_removed".to_owned(),
                breaking: false,
                detail: format!("removed type restriction {}", format_type_set(&old_set)),
            });
        }
        (None, None) => {}
    }

    // 2. Compare `required`
    let old_req = extract_string_set(old.get("required"));
    let new_req = extract_string_set(new.get("required"));
    for added in new_req.difference(&old_req) {
        out.push(SchemaChange {
            file: file.to_owned(),
            pointer: join_pointer(ptr, &format!("required/{added}")),
            kind: "required_added".to_owned(),
            breaking: true,
            detail: format!("newly required property `{added}`"),
        });
    }
    for removed in old_req.difference(&new_req) {
        out.push(SchemaChange {
            file: file.to_owned(),
            pointer: join_pointer(ptr, &format!("required/{removed}")),
            kind: "required_removed".to_owned(),
            breaking: false,
            detail: format!("property `{removed}` is no longer required"),
        });
    }

    // 3. Compare `enum` (including Some<->None transitions)
    match (
        old.get("enum").and_then(Value::as_array),
        new.get("enum").and_then(Value::as_array),
    ) {
        (Some(old_enum), Some(new_enum)) => {
            for item in old_enum {
                if !new_enum.contains(item) {
                    out.push(SchemaChange {
                        file: file.to_owned(),
                        pointer: join_pointer(ptr, "enum"),
                        kind: "enum_value_removed".to_owned(),
                        breaking: true,
                        detail: format!("removed allowed enum value {item}"),
                    });
                }
            }
            for item in new_enum {
                if !old_enum.contains(item) {
                    out.push(SchemaChange {
                        file: file.to_owned(),
                        pointer: join_pointer(ptr, "enum"),
                        kind: "enum_value_added".to_owned(),
                        breaking: false,
                        detail: format!("added allowed enum value {item}"),
                    });
                }
            }
        }
        (None, Some(new_enum)) => {
            out.push(SchemaChange {
                file: file.to_owned(),
                pointer: join_pointer(ptr, "enum"),
                kind: "enum_added".to_owned(),
                breaking: true,
                detail: format!("added enum restriction with {} allowed value(s)", new_enum.len()),
            });
        }
        (Some(_), None) => {
            out.push(SchemaChange {
                file: file.to_owned(),
                pointer: join_pointer(ptr, "enum"),
                kind: "enum_removed".to_owned(),
                breaking: false,
                detail: "removed enum restriction".to_owned(),
            });
        }
        (None, None) => {}
    }

    // 4. Compare `properties` (including Some<->None transitions)
    match (
        old.get("properties").and_then(Value::as_object),
        new.get("properties").and_then(Value::as_object),
    ) {
        (Some(old_props), Some(new_props)) => {
            let mut all_keys = BTreeSet::new();
            all_keys.extend(old_props.keys().cloned());
            all_keys.extend(new_props.keys().cloned());

            for key in all_keys {
                let child_ptr = join_pointer(ptr, &format!("properties/{key}"));
                match (old_props.get(&key), new_props.get(&key)) {
                    (Some(_), None) => out.push(SchemaChange {
                        file: file.to_owned(),
                        pointer: child_ptr,
                        kind: "property_removed".to_owned(),
                        breaking: true,
                        detail: format!("removed property `{key}`"),
                    }),
                    (None, Some(_)) => out.push(SchemaChange {
                        file: file.to_owned(),
                        pointer: child_ptr,
                        kind: "property_added".to_owned(),
                        breaking: false,
                        detail: format!("added property `{key}`"),
                    }),
                    (Some(old_child), Some(new_child)) => {
                        diff_schema_node(file, &child_ptr, old_child, new_child, out);
                    }
                    (None, None) => {}
                }
            }
        }
        (Some(old_props), None) => {
            let keys: BTreeSet<&String> = old_props.keys().collect();
            for key in keys {
                out.push(SchemaChange {
                    file: file.to_owned(),
                    pointer: join_pointer(ptr, &format!("properties/{key}")),
                    kind: "property_removed".to_owned(),
                    breaking: true,
                    detail: format!("removed property `{key}` (properties map removed)"),
                });
            }
        }
        (None, Some(new_props)) => {
            let keys: BTreeSet<&String> = new_props.keys().collect();
            for key in keys {
                out.push(SchemaChange {
                    file: file.to_owned(),
                    pointer: join_pointer(ptr, &format!("properties/{key}")),
                    kind: "property_added".to_owned(),
                    breaking: false,
                    detail: format!("added property `{key}`"),
                });
            }
        }
        (None, None) => {}
    }

    // 5. Compare `additionalProperties` (boolean tightening/relaxation and schema object recursion)
    match (old.get("additionalProperties"), new.get("additionalProperties")) {
        (None | Some(Value::Bool(true)), Some(Value::Bool(false))) => {
            out.push(SchemaChange {
                file: file.to_owned(),
                pointer: join_pointer(ptr, "additionalProperties"),
                kind: "additional_properties_restricted".to_owned(),
                breaking: true,
                detail: "additionalProperties changed from allowed to false".to_owned(),
            });
        }
        (None | Some(Value::Bool(true)), Some(Value::Object(_))) => {
            out.push(SchemaChange {
                file: file.to_owned(),
                pointer: join_pointer(ptr, "additionalProperties"),
                kind: "additional_properties_restricted".to_owned(),
                breaking: true,
                detail: "additionalProperties restricted with schema object".to_owned(),
            });
        }
        (Some(Value::Object(_)), Some(Value::Bool(false))) => {
            out.push(SchemaChange {
                file: file.to_owned(),
                pointer: join_pointer(ptr, "additionalProperties"),
                kind: "additional_properties_restricted".to_owned(),
                breaking: true,
                detail: "additionalProperties tightened from schema object to false".to_owned(),
            });
        }
        (Some(Value::Bool(false)), None | Some(Value::Bool(true))) => {
            out.push(SchemaChange {
                file: file.to_owned(),
                pointer: join_pointer(ptr, "additionalProperties"),
                kind: "additional_properties_relaxed".to_owned(),
                breaking: false,
                detail: "additionalProperties relaxed from false to allowed".to_owned(),
            });
        }
        (Some(Value::Object(_)), None | Some(Value::Bool(true))) => {
            out.push(SchemaChange {
                file: file.to_owned(),
                pointer: join_pointer(ptr, "additionalProperties"),
                kind: "additional_properties_relaxed".to_owned(),
                breaking: false,
                detail: "additionalProperties schema restriction removed".to_owned(),
            });
        }
        (Some(Value::Bool(false)), Some(Value::Object(_))) => {
            out.push(SchemaChange {
                file: file.to_owned(),
                pointer: join_pointer(ptr, "additionalProperties"),
                kind: "additional_properties_relaxed".to_owned(),
                breaking: false,
                detail: "additionalProperties relaxed from false to schema object".to_owned(),
            });
        }
        (Some(old_ap @ Value::Object(_)), Some(new_ap @ Value::Object(_))) => {
            let child_ptr = join_pointer(ptr, "additionalProperties");
            diff_schema_node(file, &child_ptr, old_ap, new_ap, out);
        }
        _ => {}
    }

    // 6. Compare array `items` when both are schema objects
    if let (Some(old_items), Some(new_items)) = (old.get("items"), new.get("items"))
        && old_items.is_object()
        && new_items.is_object()
    {
        let child_ptr = join_pointer(ptr, "items");
        diff_schema_node(file, &child_ptr, old_items, new_items, out);
    }

    // 7. Compare combinators `oneOf`, `anyOf`, `allOf`
    for combinator in ["oneOf", "anyOf", "allOf"] {
        match (
            old.get(combinator).and_then(Value::as_array),
            new.get(combinator).and_then(Value::as_array),
        ) {
            (Some(old_arr), Some(new_arr)) => {
                let shared_len = old_arr.len().min(new_arr.len());
                for i in 0..shared_len {
                    let child_ptr = join_pointer(ptr, &format!("{combinator}/{i}"));
                    diff_schema_node(file, &child_ptr, &old_arr[i], &new_arr[i], out);
                }
                if combinator == "allOf" {
                    if new_arr.len() > old_arr.len() {
                        for i in old_arr.len()..new_arr.len() {
                            out.push(SchemaChange {
                                file: file.to_owned(),
                                pointer: join_pointer(ptr, &format!("allOf/{i}")),
                                kind: "allOf_branch_added".to_owned(),
                                breaking: true,
                                detail: format!("added allOf constraint branch at index {i}"),
                            });
                        }
                    } else if old_arr.len() > new_arr.len() {
                        for i in new_arr.len()..old_arr.len() {
                            out.push(SchemaChange {
                                file: file.to_owned(),
                                pointer: join_pointer(ptr, &format!("allOf/{i}")),
                                kind: "allOf_branch_removed".to_owned(),
                                breaking: false,
                                detail: format!("removed allOf constraint branch at index {i}"),
                            });
                        }
                    }
                } else if old_arr.len() > new_arr.len() {
                    for i in new_arr.len()..old_arr.len() {
                        out.push(SchemaChange {
                            file: file.to_owned(),
                            pointer: join_pointer(ptr, &format!("{combinator}/{i}")),
                            kind: format!("{combinator}_branch_removed"),
                            breaking: true,
                            detail: format!("removed {combinator} variant at index {i}"),
                        });
                    }
                } else if new_arr.len() > old_arr.len() {
                    for i in old_arr.len()..new_arr.len() {
                        out.push(SchemaChange {
                            file: file.to_owned(),
                            pointer: join_pointer(ptr, &format!("{combinator}/{i}")),
                            kind: format!("{combinator}_branch_added"),
                            breaking: false,
                            detail: format!("added {combinator} variant at index {i}"),
                        });
                    }
                }
            }
            (None, Some(new_arr)) => {
                out.push(SchemaChange {
                    file: file.to_owned(),
                    pointer: join_pointer(ptr, combinator),
                    kind: format!("{combinator}_added"),
                    breaking: true,
                    detail: format!("added {combinator} constraint with {} branch(es)", new_arr.len()),
                });
            }
            (Some(_), None) => {
                out.push(SchemaChange {
                    file: file.to_owned(),
                    pointer: join_pointer(ptr, combinator),
                    kind: format!("{combinator}_removed"),
                    breaking: false,
                    detail: format!("removed {combinator} constraint"),
                });
            }
            (None, None) => {}
        }
    }

    // 8. Compare `$defs` and `definitions` (including Some<->None transitions)
    for defs_key in ["$defs", "definitions"] {
        match (
            old.get(defs_key).and_then(Value::as_object),
            new.get(defs_key).and_then(Value::as_object),
        ) {
            (Some(old_defs), Some(new_defs)) => {
                let mut def_names = BTreeSet::new();
                def_names.extend(old_defs.keys().cloned());
                def_names.extend(new_defs.keys().cloned());
                for name in def_names {
                    let child_ptr = join_pointer(ptr, &format!("{defs_key}/{name}"));
                    match (old_defs.get(&name), new_defs.get(&name)) {
                        (Some(_), None) => out.push(SchemaChange {
                            file: file.to_owned(),
                            pointer: child_ptr,
                            kind: "definition_removed".to_owned(),
                            breaking: true,
                            detail: format!("removed schema definition `{name}`"),
                        }),
                        (None, Some(_)) => out.push(SchemaChange {
                            file: file.to_owned(),
                            pointer: child_ptr,
                            kind: "definition_added".to_owned(),
                            breaking: false,
                            detail: format!("added schema definition `{name}`"),
                        }),
                        (Some(old_def), Some(new_def)) => {
                            diff_schema_node(file, &child_ptr, old_def, new_def, out);
                        }
                        (None, None) => {}
                    }
                }
            }
            (Some(old_defs), None) => {
                let names: BTreeSet<&String> = old_defs.keys().collect();
                for name in names {
                    out.push(SchemaChange {
                        file: file.to_owned(),
                        pointer: join_pointer(ptr, &format!("{defs_key}/{name}")),
                        kind: "definition_removed".to_owned(),
                        breaking: true,
                        detail: format!("removed schema definition `{name}` ({defs_key} map removed)"),
                    });
                }
            }
            (None, Some(new_defs)) => {
                let names: BTreeSet<&String> = new_defs.keys().collect();
                for name in names {
                    out.push(SchemaChange {
                        file: file.to_owned(),
                        pointer: join_pointer(ptr, &format!("{defs_key}/{name}")),
                        kind: "definition_added".to_owned(),
                        breaking: false,
                        detail: format!("added schema definition `{name}`"),
                    });
                }
            }
            (None, None) => {}
        }
    }
}

fn normalize_schema_types(val: &Value) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    match val {
        Value::String(s) => {
            set.insert(s.clone());
        }
        Value::Array(arr) => {
            for item in arr {
                if let Some(s) = item.as_str() {
                    set.insert(s.to_owned());
                }
            }
        }
        _ => {}
    }
    set
}

fn format_type_set(set: &BTreeSet<String>) -> String {
    if set.len() == 1 {
        set.iter().next().cloned().unwrap_or_default()
    } else {
        let items: Vec<&str> = set.iter().map(String::as_str).collect();
        format!("[{}]", items.join(", "))
    }
}

fn extract_string_set(val: Option<&Value>) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    if let Some(arr) = val.and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str() {
                set.insert(s.to_owned());
            }
        }
    }
    set
}

fn join_pointer(base: &str, seg: &str) -> String {
    if base.is_empty() {
        format!("/{seg}")
    } else {
        format!("{base}/{seg}")
    }
}

fn matches_schema_filter(rel: &str, filters: &[String]) -> bool {
    if filters.is_empty() {
        return rel.ends_with(".schema.json");
    }
    filters.iter().any(|f| {
        rel == f || ((f == "." || rel.starts_with(&format!("{f}/"))) && rel.ends_with(".json"))
    })
}

/// Enforce active Kiln claim scopes against all staged files in the git index.
pub fn run_claim_fence(args: &PreCommitClaimFenceArgs) -> Result<i32> {
    let report = evaluate_claim_fence(args)?;

    if args.json {
        print_json(&report)?;
    } else if !report.active {
        if let Some(note) = &report.note {
            println!("lattice pre-commit claim-fence: INACTIVE ({note})");
        } else {
            println!("lattice pre-commit claim-fence: INACTIVE (no scopes or KILN_SESSION_ID set)");
        }
    } else if report.passed {
        println!(
            "lattice pre-commit claim-fence: PASS ({} staged file(s) inside {} scope(s))",
            report.staged_count,
            report.scopes.len()
        );
    } else {
        for path in &report.outside_fence {
            eprintln!("lattice pre-commit claim-fence [FAIL]: staged file outside claimed fence: {path}");
        }
    }

    Ok(if report.passed { 0 } else { 1 })
}

/// Programmatic entry point for [`run_claim_fence`].
pub fn evaluate_claim_fence(args: &PreCommitClaimFenceArgs) -> Result<ClaimFenceReport> {
    let caller_env = collect_process_claim_env();
    let git_env = collect_process_git_env();
    evaluate_claim_fence_with_env(args, &caller_env, &git_env)
}

/// Programmatic entry point for [`run_claim_fence`] using explicit caller and git environment maps
/// (zero daemon-process `std::env::var` fallbacks).
pub fn evaluate_claim_fence_with_env(
    args: &PreCommitClaimFenceArgs,
    caller_env: &BTreeMap<String, String>,
    git_env: &BTreeMap<String, String>,
) -> Result<ClaimFenceReport> {
    let repo_root = resolve_repo_root_with_env(args.repo.as_deref(), git_env)?;
    let session = args
        .session
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            caller_env
                .get("KILN_SESSION_ID")
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        });

    let raw_scopes: Vec<String> = if !args.scopes.is_empty() {
        args.scopes.clone()
    } else {
        caller_env
            .get("KILN_CLAIM_SCOPES")
            .cloned()
            .into_iter()
            .collect()
    };

    let scopes = parse_claim_scopes(&raw_scopes);
    if scopes.is_empty() {
        let note = session.as_ref().map(|_| {
            "KILN_SESSION_ID set without KILN_CLAIM_SCOPES; pass --scope or export KILN_CLAIM_SCOPES to enforce"
                .to_owned()
        });
        return Ok(ClaimFenceReport {
            schema: PRE_COMMIT_CLAIM_FENCE_SCHEMA.to_owned(),
            status: "inactive".to_owned(),
            active: false,
            session,
            scopes,
            staged_count: 0,
            outside_fence: Vec::new(),
            passed: true,
            note,
        });
    }

    let staged_files = list_staged_file_names_with_env(&repo_root, git_env)?;
    let allows_all = scopes.iter().any(|s| s == ".");
    let mut outside_fence = Vec::new();
    if !allows_all {
        for rel in &staged_files {
            if !is_path_within_scopes(rel, &scopes) {
                outside_fence.push(rel.clone());
            }
        }
    }
    outside_fence.sort();

    let passed = outside_fence.is_empty();
    Ok(ClaimFenceReport {
        schema: PRE_COMMIT_CLAIM_FENCE_SCHEMA.to_owned(),
        status: if passed { "pass" } else { "fail" }.to_owned(),
        active: true,
        session,
        scopes,
        staged_count: staged_files.len(),
        outside_fence,
        passed,
        note: None,
    })
}

fn parse_claim_scopes(raw: &[String]) -> Vec<String> {
    let mut out = BTreeSet::new();
    for entry in raw {
        for token in entry.split([',', '\n', '\r']) {
            let trimmed = token.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed == "." || trimmed == "./" {
                out.insert(".".to_owned());
                continue;
            }
            let normalized = normalize_prefix(trimmed);
            if !normalized.is_empty() {
                out.insert(normalized);
            }
        }
    }
    out.into_iter().collect()
}

fn is_path_within_scopes(rel: &str, scopes: &[String]) -> bool {
    let clean = rel.trim_start_matches("./");
    scopes.iter().any(|scope| {
        scope == "." || clean == scope || clean.starts_with(&format!("{scope}/"))
    })
}

/// Idempotently attach or update a `Lattice-Receipt: <tree_oid>:<workflow_revision_12>` trailer
/// in `args.msg_file` when a valid passing receipt exists for the staged tree OID.
///
/// Never fails the commit if no receipt exists or if the receipt is invalid/stale; strips any
/// stale `Lattice-Receipt:` trailer whose `tree_oid` does not match the current staged tree OID.
pub fn run_commit_msg_trailer(args: &PreCommitCommitMsgArgs) -> Result<i32> {
    let git_env = collect_process_git_env();
    let repo_root = resolve_repo_root_with_env(args.repo.as_deref(), &git_env)?;
    let tree_oid = compute_staged_tree_oid_with_env(&repo_root, &git_env)?;
    let cache_dir = match &args.cache_dir {
        Some(dir) => dir.clone(),
        None => resolve_default_store_dir_with_env(&repo_root, &git_env)?,
    };

    let existing = match fs::read_to_string(&args.msg_file) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(source) => return Err(Error::Io { source }),
    };

    let updated = match load_valid_receipt(&cache_dir, args.shared_cas.as_deref(), &tree_oid) {
        Some(receipt) => upsert_receipt_trailer(&existing, &receipt.tree_oid, &receipt.workflow_revision),
        None => strip_stale_receipt_trailers(&existing, &tree_oid),
    };

    if updated != existing {
        write_text_atomic(&args.msg_file, &updated)?;
    }
    Ok(0)
}

/// Remove any `Lattice-Receipt:` trailer in the commit body whose `tree_oid` differs from
/// `current_tree_oid` (e.g. during `git commit --amend` after staging new changes).
#[must_use]
pub fn strip_stale_receipt_trailers(msg: &str, current_tree_oid: &str) -> String {
    let lines: Vec<&str> = msg.lines().collect();
    let comment_split = find_comment_block_start(&lines);
    let (body_slice, comment_slice) = lines.split_at(comment_split);

    let mut removed_any = false;
    let mut body: Vec<&str> = Vec::with_capacity(body_slice.len());
    for &line in body_slice {
        if is_lattice_receipt_trailer(line) {
            let trailer_tree = extract_receipt_trailer_tree_oid(line);
            if trailer_tree != Some(current_tree_oid) {
                removed_any = true;
                continue;
            }
        }
        body.push(line);
    }

    if !removed_any {
        return msg.to_owned();
    }

    while body.last().is_some_and(|line| line.trim().is_empty()) {
        body.pop();
    }

    let mut out = String::with_capacity(msg.len());
    for line in &body {
        out.push_str(line);
        out.push('\n');
    }
    if !comment_slice.is_empty() {
        if !body.is_empty() && !comment_slice[0].trim().is_empty() {
            out.push('\n');
        }
        for line in comment_slice {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// Idempotently insert or replace `Lattice-Receipt: <tree_oid>:<rev12>` in a commit message,
/// placing it before trailing `#` comment lines (or git scissors) and replacing any stale trailer.
///
/// If the commit body is empty (e.g. interactive `git commit` with only comment lines), skips
/// inserting a trailer so aborting the editor without typing a message still aborts cleanly.
#[must_use]
pub fn upsert_receipt_trailer(msg: &str, tree_oid: &str, workflow_revision: &str) -> String {
    let rev12: String = workflow_revision.chars().take(12).collect();
    let trailer_line = format!("{RECEIPT_TRAILER_PREFIX} {tree_oid}:{rev12}");

    let lines: Vec<&str> = msg.lines().collect();
    let comment_split = find_comment_block_start(&lines);
    let (body_slice, comment_slice) = lines.split_at(comment_split);

    let mut had_stale_trailer = false;
    let mut body: Vec<&str> = Vec::with_capacity(body_slice.len());
    for &line in body_slice {
        if is_lattice_receipt_trailer(line) {
            had_stale_trailer = true;
            continue;
        }
        body.push(line);
    }

    while body.last().is_some_and(|line| line.trim().is_empty()) {
        body.pop();
    }

    // Empty body (interactive `git commit`): never insert a trailer, otherwise closing the editor
    // without typing a message would produce a non-empty commit!
    if body.is_empty() {
        if !had_stale_trailer {
            return msg.to_owned();
        }
        let mut out = String::with_capacity(msg.len());
        for line in comment_slice {
            out.push_str(line);
            out.push('\n');
        }
        return out;
    }

    let mut out = String::with_capacity(msg.len() + trailer_line.len() + 8);
    for line in &body {
        out.push_str(line);
        out.push('\n');
    }
    if !body_ends_with_trailer_block(&body) {
        out.push('\n');
    }
    out.push_str(&trailer_line);
    out.push('\n');

    if !comment_slice.is_empty() {
        if !comment_slice[0].trim().is_empty() {
            out.push('\n');
        }
        for line in comment_slice {
            out.push_str(line);
            out.push('\n');
        }
    }

    out
}

fn find_comment_block_start(lines: &[&str]) -> usize {
    // When git scissors (`git commit -v`) is present, start the backward `#`/blank scan from
    // `scissors_idx` so comment lines immediately preceding scissors stay in the comment block.
    let scan_end = lines
        .iter()
        .position(|line| line.starts_with(GIT_SCISSORS_PREFIX))
        .unwrap_or(lines.len());

    let mut idx = scan_end;
    let mut saw_comment = scan_end < lines.len();
    let mut first_comment = scan_end;
    while idx > 0 {
        let line = lines[idx - 1];
        if line.starts_with('#') {
            saw_comment = true;
            first_comment = idx - 1;
            idx -= 1;
        } else if line.trim().is_empty() {
            idx -= 1;
        } else {
            break;
        }
    }

    if saw_comment { first_comment } else { lines.len() }
}

fn is_lattice_receipt_trailer(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.len() >= RECEIPT_TRAILER_PREFIX.len()
        && trimmed[..RECEIPT_TRAILER_PREFIX.len()].eq_ignore_ascii_case(RECEIPT_TRAILER_PREFIX)
}

fn extract_receipt_trailer_tree_oid(line: &str) -> Option<&str> {
    if !is_lattice_receipt_trailer(line) {
        return None;
    }
    let trimmed = line.trim_start();
    let value = trimmed[RECEIPT_TRAILER_PREFIX.len()..].trim();
    let oid = value.split(':').next()?.trim();
    (!oid.is_empty()).then_some(oid)
}

fn body_ends_with_trailer_block(body: &[&str]) -> bool {
    // A 1-line conventional commit subject (e.g. `feat: add guard`) is NEVER a trailer block;
    // git trailers require a blank line separating the trailer paragraph from the subject/body.
    let mut idx = body.len();
    let mut trailer_count = 0usize;
    while idx > 0 {
        let line = body[idx - 1];
        if line.trim().is_empty() {
            return trailer_count > 0;
        }
        if !is_git_trailer_line(line) {
            return false;
        }
        trailer_count += 1;
        idx -= 1;
    }
    // Reached index 0 without encountering a blank line -> this is the subject line, not a trailer block.
    false
}

fn is_git_trailer_line(line: &str) -> bool {
    static TRAILER_RE: OnceLock<Regex> = OnceLock::new();
    let re = TRAILER_RE.get_or_init(|| {
        Regex::new(r"^[A-Za-z][A-Za-z0-9-]*:\s+\S").expect("valid git trailer regex")
    });
    re.is_match(line.trim_end())
}

fn receipt_is_valid_for_tree(receipt: &PreCommitReceipt, tree_oid: &str) -> bool {
    receipt.schema == PRE_COMMIT_RECEIPT_SCHEMA
        && receipt.tree_oid == tree_oid
        && receipt.succeeded
        && receipt.strict
        && receipt.run_sim
        && receipt.worktree_clean
        && !receipt.workflow_revision.trim().is_empty()
}

fn load_valid_receipt(cache_dir: &Path, shared_cas: Option<&Path>, tree_oid: &str) -> Option<PreCommitReceipt> {
    let mut candidates = vec![cache_dir.join("receipts").join(format!("{tree_oid}.json"))];
    if let Some(cas) = shared_cas {
        candidates.push(cas.join("receipts").join(format!("{tree_oid}.json")));
        candidates.push(cas.join(format!("{tree_oid}.json")));
    }

    for candidate in candidates {
        let Ok(raw) = fs::read_to_string(&candidate) else {
            continue;
        };
        let Ok(receipt) = serde_json::from_str::<PreCommitReceipt>(&raw) else {
            continue;
        };
        if receipt_is_valid_for_tree(&receipt, tree_oid) {
            return Some(receipt);
        }
    }

    // Also scan keyed shared CAS receipts (`<cas>/receipts/<blake3>.json`), preferring the
    // default `workflows/pre-commit.ncl` receipt and newest timestamp.
    if let Some(cas) = shared_cas {
        let receipts_dir = cas.join("receipts");
        if let Ok(entries) = fs::read_dir(&receipts_dir) {
            let mut best: Option<PreCommitReceipt> = None;
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let Ok(raw) = fs::read_to_string(&path) else {
                    continue;
                };
                let Ok(receipt) = serde_json::from_str::<PreCommitReceipt>(&raw) else {
                    continue;
                };
                if !receipt_is_valid_for_tree(&receipt, tree_oid) {
                    continue;
                }
                let is_default = receipt.workflow_path.trim().trim_start_matches("./")
                    == "workflows/pre-commit.ncl";
                let replace = match &best {
                    None => true,
                    Some(prev) => {
                        let prev_default = prev.workflow_path.trim().trim_start_matches("./")
                            == "workflows/pre-commit.ncl";
                        (is_default && !prev_default)
                            || (is_default == prev_default
                                && receipt.timestamp_epoch_secs > prev.timestamp_epoch_secs)
                    }
                };
                if replace {
                    best = Some(receipt);
                }
            }
            if best.is_some() {
                return best;
            }
        }
    }
    None
}

/// Analyze staged Rust diffs (`-U0`) to emit deterministic minimal `cargo test` module filters.
pub fn run_impact_tests(args: &PreCommitImpactTestsArgs) -> Result<i32> {
    let repo_root = resolve_repo_root(args.repo.as_deref())?;
    let report = analyze_impact_tests(&repo_root)?;

    if args.json {
        print_json(&report)?;
    } else if report.recommended_commands.is_empty() {
        println!("lattice pre-commit impact-tests: no staged Rust changes");
    } else {
        println!(
            "lattice pre-commit impact-tests: {} file(s), {} module filter(s), {} function(s)",
            report.changed_files.len(),
            report.module_filters.len(),
            report.touched_functions.len()
        );
        for cmd in &report.recommended_commands {
            println!("  {cmd}");
        }
    }

    Ok(0)
}

/// Run staged Rust unified-diff impact analysis against `repo_root`.
pub fn analyze_impact_tests(repo_root: &Path) -> Result<ImpactTestsReport> {
    let output = Command::new("git")
        .args(["-c", "core.quotePath=false"])
        .arg("-C")
        .arg(repo_root)
        .args([
            "diff",
            "--cached",
            "--no-ext-diff",
            "--no-color",
            "-U0",
            "--",
            "*.rs",
        ])
        .output()
        .map_err(|source| Error::Io { source })?;
    if !output.status.success() {
        return Err(Error::Config {
            message: format!(
                "git diff --cached for impact-tests failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        });
    }
    let diff_text = String::from_utf8_lossy(&output.stdout);
    Ok(parse_rust_diff_impact(repo_root, &diff_text))
}

/// Pure parser turning `git diff --cached -U0 -- '*.rs'` output into deterministic
/// crate/module/function impact filters.
#[must_use]
pub fn parse_rust_diff_impact(repo_root: &Path, diff_text: &str) -> ImpactTestsReport {
    static FN_RE: OnceLock<Regex> = OnceLock::new();
    let fn_re = FN_RE.get_or_init(|| {
        Regex::new(
            r#"(?:\bpub(?:\([^)]*\))?\s+)?(?:default\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?(?:extern\s+(?:"[^"]*"\s+)?)?\bfn\s+([A-Za-z_][A-Za-z0-9_]*)\b"#,
        )
        .expect("valid rust fn regex")
    });

    let mut crate_cache: BTreeMap<PathBuf, Option<(String, PathBuf)>> = BTreeMap::new();
    let mut changed_files = BTreeSet::new();
    let mut touched_crates = BTreeSet::new();
    let mut touched_modules = BTreeSet::new();
    let mut touched_functions = BTreeSet::new();
    let mut integration_tests = BTreeSet::new();
    let mut module_filters = BTreeSet::new();
    let mut crate_lib_filters: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut crate_full_lib: BTreeSet<String> = BTreeSet::new();

    let mut current_old_file: Option<String> = None;
    let mut current_file: Option<String> = None;
    let mut current_meta: Option<(String, Option<String>, Option<String>)> = None;

    for line in diff_text.lines() {
        if let Some(old_path) = line.strip_prefix("--- a/") {
            current_old_file = Some(old_path.to_owned());
            continue;
        }
        if let Some(new_path) = line.strip_prefix("+++ ") {
            let resolved_file = if let Some(stripped) = new_path.strip_prefix("b/") {
                Some(stripped.to_owned())
            } else if new_path == "/dev/null" {
                current_old_file.clone()
            } else {
                None
            };

            current_file = resolved_file.clone();
            current_meta = resolved_file.map(|rel| {
                changed_files.insert(rel.clone());
                let (crate_name, crate_root) = resolve_rust_crate(repo_root, &rel, &mut crate_cache);
                touched_crates.insert(crate_name.clone());
                let (module_path, test_target) = derive_rust_module_or_test(&crate_root, repo_root, &rel);
                if let Some(target) = &test_target {
                    integration_tests.insert(TouchedIntegrationTest {
                        crate_name: crate_name.clone(),
                        test_target: target.clone(),
                        file: rel.clone(),
                    });
                } else {
                    touched_modules.insert(TouchedRustModule {
                        crate_name: crate_name.clone(),
                        module_path: module_path.clone(),
                        file: rel.clone(),
                    });
                    if let Some(mod_path) = &module_path {
                        module_filters.insert(mod_path.clone());
                        crate_lib_filters
                            .entry(crate_name.clone())
                            .or_default()
                            .insert(mod_path.clone());
                    } else {
                        crate_full_lib.insert(crate_name.clone());
                    }
                }
                (crate_name, module_path, test_target)
            });
            continue;
        }

        let Some(file) = &current_file else {
            continue;
        };
        let Some((crate_name, module_path, _)) = &current_meta else {
            continue;
        };

        if let Some(hunk_ctx) = extract_hunk_context(line) {
            for caps in fn_re.captures_iter(hunk_ctx) {
                if let Some(m) = caps.get(1) {
                    touched_functions.insert(TouchedRustFunction {
                        crate_name: crate_name.clone(),
                        module_path: module_path.clone(),
                        file: file.clone(),
                        function: m.as_str().to_owned(),
                    });
                }
            }
            continue;
        }

        if (line.starts_with('+') && !line.starts_with("+++"))
            || (line.starts_with('-') && !line.starts_with("---"))
        {
            let body = &line[1..];
            for caps in fn_re.captures_iter(body) {
                if let Some(m) = caps.get(1) {
                    touched_functions.insert(TouchedRustFunction {
                        crate_name: crate_name.clone(),
                        module_path: module_path.clone(),
                        file: file.clone(),
                        function: m.as_str().to_owned(),
                    });
                }
            }
        }
    }

    let mut recommended_commands = Vec::new();
    for crate_name in &touched_crates {
        if crate_full_lib.contains(crate_name) {
            recommended_commands.push(format!("cargo test --locked -p {crate_name} --lib"));
        } else if let Some(filters) = crate_lib_filters.get(crate_name) {
            for filter in filters {
                recommended_commands.push(format!("cargo test --locked -p {crate_name} --lib {filter}"));
            }
        }
    }
    for test in &integration_tests {
        recommended_commands.push(format!(
            "cargo test --locked -p {} --test {}",
            test.crate_name, test.test_target
        ));
    }

    ImpactTestsReport {
        schema: PRE_COMMIT_IMPACT_TESTS_SCHEMA.to_owned(),
        changed_files: changed_files.into_iter().collect(),
        touched_crates: touched_crates.into_iter().collect(),
        touched_modules: touched_modules.into_iter().collect(),
        touched_functions: touched_functions.into_iter().collect(),
        integration_tests: integration_tests.into_iter().collect(),
        module_filters: module_filters.into_iter().collect(),
        recommended_commands,
    }
}

fn extract_hunk_context(line: &str) -> Option<&str> {
    if !line.starts_with("@@ ") {
        return None;
    }
    let rest = &line[3..];
    let end = rest.find(" @@")?;
    let ctx = rest[end + 3..].trim();
    (!ctx.is_empty()).then_some(ctx)
}

fn resolve_rust_crate(
    repo_root: &Path,
    rel_file: &str,
    cache: &mut BTreeMap<PathBuf, Option<(String, PathBuf)>>,
) -> (String, PathBuf) {
    let abs = repo_root.join(rel_file);
    let mut cursor = abs.parent().map(Path::to_path_buf);

    while let Some(dir) = cursor {
        if let Some(cached) = cache.get(&dir) {
            if let Some(found) = cached {
                return found.clone();
            }
        } else {
            let manifest = dir.join("Cargo.toml");
            let entry = if manifest.is_file() {
                parse_package_name(&manifest).map(|name| (name, dir.clone()))
            } else {
                None
            };
            cache.insert(dir.clone(), entry.clone());
            if let Some(found) = entry {
                return found;
            }
        }

        if dir == repo_root {
            break;
        }
        cursor = dir.parent().map(Path::to_path_buf);
    }

    let fallback_name = repo_root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("workspace")
        .to_owned();
    (fallback_name, repo_root.to_path_buf())
}

fn parse_package_name(manifest_path: &Path) -> Option<String> {
    let text = fs::read_to_string(manifest_path).ok()?;
    let parsed: toml::Value = toml::from_str(&text).ok()?;
    parsed
        .get("package")
        .and_then(|p| p.get("name"))
        .and_then(toml::Value::as_str)
        .map(ToOwned::to_owned)
}

fn derive_rust_module_or_test(
    crate_root: &Path,
    repo_root: &Path,
    rel_file: &str,
) -> (Option<String>, Option<String>) {
    let abs = repo_root.join(rel_file);
    let rel_to_crate = abs.strip_prefix(crate_root).unwrap_or_else(|_| Path::new(rel_file));
    let rel_str = rel_to_crate.to_string_lossy().replace('\\', "/");

    if let Some(rest) = rel_str.strip_prefix("tests/")
        && let Some(stem) = rest.strip_suffix(".rs")
        && !stem.contains('/')
    {
        return (None, Some(stem.to_owned()));
    }

    if let Some(rest) = rel_str.strip_prefix("src/") {
        if matches!(rest, "lib.rs" | "main.rs") {
            return (None, None);
        }
        let without_ext = rest.strip_suffix(".rs").unwrap_or(rest);
        let parts: Vec<&str> = without_ext
            .split('/')
            .filter(|seg| !seg.is_empty() && *seg != "mod")
            .collect();
        if !parts.is_empty() {
            return (Some(parts.join("::")), None);
        }
    }

    (None, None)
}

fn resolve_repo_root(explicit: Option<&Path>) -> Result<PathBuf> {
    let git_env = collect_process_git_env();
    resolve_repo_root_with_env(explicit, &git_env)
}

fn resolve_repo_root_with_env(
    explicit: Option<&Path>,
    git_env: &BTreeMap<String, String>,
) -> Result<PathBuf> {
    let base = match explicit {
        Some(path) => path.to_path_buf(),
        None => std::env::current_dir().map_err(|source| Error::Io { source })?,
    };
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(&base).args(["rev-parse", "--show-toplevel"]);
    apply_git_env(&mut cmd, git_env);
    let output = cmd.output().map_err(|source| Error::Io { source })?;
    if !output.status.success() {
        return Err(Error::Config {
            message: format!(
                "git rev-parse --show-toplevel failed in {}: {}",
                base.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        });
    }
    let root = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if root.is_empty() {
        return Err(Error::Config {
            message: format!("empty git toplevel returned for {}", base.display()),
        });
    }
    Ok(PathBuf::from(root))
}

fn resolve_default_store_dir_with_env(
    repo_root: &Path,
    git_env: &BTreeMap<String, String>,
) -> Result<PathBuf> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "--git-path", "lattice-precommit-store"]);
    apply_git_env(&mut cmd, git_env);
    let output = cmd.output().map_err(|source| Error::Io { source })?;
    if !output.status.success() {
        return Err(Error::Config {
            message: format!(
                "git rev-parse --git-path lattice-precommit-store failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        });
    }
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let path = PathBuf::from(raw);
    Ok(if path.is_absolute() {
        path
    } else {
        repo_root.join(path)
    })
}

fn compute_staged_tree_oid_with_env(
    repo_root: &Path,
    git_env: &BTreeMap<String, String>,
) -> Result<String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo_root).arg("write-tree");
    apply_git_env(&mut cmd, git_env);
    let output = cmd.output().map_err(|source| Error::Io { source })?;
    if !output.status.success() {
        return Err(Error::Config {
            message: format!(
                "git write-tree failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        });
    }
    let oid = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if oid.is_empty() {
        return Err(Error::Config {
            message: "git write-tree returned empty tree OID".to_owned(),
        });
    }
    Ok(oid)
}

fn list_staged_file_names_with_env(
    repo_root: &Path,
    git_env: &BTreeMap<String, String>,
) -> Result<Vec<String>> {
    let mut cmd = Command::new("git");
    cmd.args(["-c", "core.quotePath=false", "-c", "diff.renames=false"])
        .arg("-C")
        .arg(repo_root)
        .args(["diff", "--cached", "--name-only", "--no-renames", "-z"]);
    apply_git_env(&mut cmd, git_env);
    let output = cmd.output().map_err(|source| Error::Io { source })?;
    if !output.status.success() {
        return Err(Error::Config {
            message: format!(
                "git diff --cached --name-only failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        });
    }
    let mut files = Vec::new();
    for entry in output.stdout.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let path = std::str::from_utf8(entry).map_err(|_| Error::Config {
            message: "staged path is not valid UTF-8".to_owned(),
        })?;
        files.push(path.to_owned());
    }
    files.sort();
    Ok(files)
}

fn list_staged_paths_with_status_with_env(
    repo_root: &Path,
    git_env: &BTreeMap<String, String>,
) -> Result<Vec<(String, String)>> {
    let mut cmd = Command::new("git");
    cmd.args(["-c", "core.quotePath=false", "-c", "diff.renames=false"])
        .arg("-C")
        .arg(repo_root)
        .args(["diff", "--cached", "--name-status", "--no-renames", "-z"]);
    apply_git_env(&mut cmd, git_env);
    let output = cmd.output().map_err(|source| Error::Io { source })?;
    if !output.status.success() {
        return Err(Error::Config {
            message: format!(
                "git diff --cached --name-status failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        });
    }
    let mut out = Vec::new();
    let mut iter = output.stdout.split(|&b| b == 0).filter(|s| !s.is_empty());
    while let Some(status_bytes) = iter.next() {
        let Some(path_bytes) = iter.next() else {
            break;
        };
        let status = std::str::from_utf8(status_bytes)
            .map_err(|_| Error::Config {
                message: "git diff status is not valid UTF-8".to_owned(),
            })?
            .to_owned();
        let path = std::str::from_utf8(path_bytes)
            .map_err(|_| Error::Config {
                message: "staged path is not valid UTF-8".to_owned(),
            })?
            .to_owned();
        out.push((status, path));
    }
    out.sort_by(|a, b| a.1.cmp(&b.1));
    Ok(out)
}

fn read_head_blob_with_env(
    repo_root: &Path,
    rel: &str,
    git_env: &BTreeMap<String, String>,
) -> Result<Option<Vec<u8>>> {
    let spec = format!("HEAD:{rel}");
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo_root).args(["show", &spec]);
    apply_git_env(&mut cmd, git_env);
    let output = cmd.output().map_err(|source| Error::Io { source })?;
    if !output.status.success() {
        return Ok(None);
    }
    Ok(Some(output.stdout))
}

fn read_staged_blob_with_env(
    repo_root: &Path,
    rel: &str,
    git_env: &BTreeMap<String, String>,
) -> Result<Vec<u8>> {
    let spec = format!(":{rel}");
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo_root).args(["show", &spec]);
    apply_git_env(&mut cmd, git_env);
    let output = cmd.output().map_err(|source| Error::Io { source })?;
    if !output.status.success() {
        return Err(Error::Config {
            message: format!(
                "git show :{rel} failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        });
    }
    Ok(output.stdout)
}

fn normalize_prefix(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed == "." || trimmed == "./" {
        return ".".to_owned();
    }
    trimmed
        .trim_start_matches("./")
        .trim_end_matches('/')
        .to_owned()
}

fn write_text_atomic(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| Error::Io { source })?;
    }
    static ATOMIC_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = ATOMIC_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("msg");
    let tmp_path = path.with_file_name(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp_path)
        .map_err(|source| Error::Io { source })?;
    file.write_all(content.as_bytes())
        .map_err(|source| Error::Io { source })?;
    drop(file);
    fs::rename(&tmp_path, path).map_err(|source| Error::Io { source })?;
    Ok(())
}

fn print_json<T: Serialize>(value: &T) -> Result<()> {
    let text = serde_json::to_string_pretty(value).map_err(|err| Error::Config {
        message: format!("failed to serialize JSON output: {err}"),
    })?;
    println!("{text}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_json_schemas_detects_all_four_breaking_classes() {
        let old = serde_json::json!({
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": { "type": "string" },
                "count": { "type": "integer" },
                "status": { "type": "string", "enum": ["open", "closed", "archived"] },
                "legacy": { "type": "boolean" }
            }
        });
        let new = serde_json::json!({
            "type": "object",
            "required": ["id", "count"],
            "properties": {
                "id": { "type": "string" },
                "count": { "type": "string" },
                "status": { "type": "string", "enum": ["open", "closed"] },
                "extra": { "type": "number" }
            }
        });

        let changes = diff_json_schemas("api.schema.json", &old, &new);
        let breaking_kinds: BTreeSet<&str> = changes
            .iter()
            .filter(|c| c.breaking)
            .map(|c| c.kind.as_str())
            .collect();

        assert!(breaking_kinds.contains("property_removed"));
        assert!(breaking_kinds.contains("type_changed"));
        assert!(breaking_kinds.contains("required_added"));
        assert!(breaking_kinds.contains("enum_value_removed"));
        assert!(changes.iter().any(|c| !c.breaking && c.kind == "property_added"));
    }

    #[test]
    fn upsert_receipt_trailer_is_idempotent_and_preserves_comments() {
        let initial = "feat: add semantic guards\n\nBody paragraph.\n\n# Please enter the commit message.\n# Changes to be committed:\n";
        let once = upsert_receipt_trailer(initial, "0123456789abcdef0123456789abcdef01234567", "abcdef1234567890");
        assert!(once.contains("Lattice-Receipt: 0123456789abcdef0123456789abcdef01234567:abcdef123456\n\n# Please enter"));

        let twice = upsert_receipt_trailer(&once, "0123456789abcdef0123456789abcdef01234567", "abcdef1234567890");
        assert_eq!(once, twice);

        let updated = upsert_receipt_trailer(&twice, "fedcba9876543210fedcba9876543210fedcba98", "9999888877776666");
        assert_eq!(updated.matches("Lattice-Receipt:").count(), 1);
        assert!(updated.contains("Lattice-Receipt: fedcba9876543210fedcba9876543210fedcba98:999988887777"));
    }

    #[test]
    fn diff_json_schemas_handles_combinators_additional_properties_and_presence_transitions() {
        let old = serde_json::json!({
            "type": "object",
            "additionalProperties": true,
            "oneOf": [
                { "type": "object", "properties": { "a": { "type": "string" } } },
                { "type": "object", "properties": { "b": { "type": "integer" } } }
            ],
            "anyOf": [
                { "properties": { "x": { "type": "string" } } }
            ],
            "allOf": [
                { "properties": { "base": { "type": "string" } } }
            ],
            "$defs": {
                "OldDef": { "type": "string" }
            }
        });
        let new = serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "oneOf": [
                { "type": "object", "properties": { "a": { "type": "integer" } } }
            ],
            "anyOf": [
                { "properties": { "x": { "type": "string", "enum": ["only"] } } }
            ],
            "allOf": [
                { "properties": { "base": { "type": "string" } } },
                { "required": ["extra"] }
            ]
        });

        let changes = diff_json_schemas("combo.schema.json", &old, &new);
        let breaking_kinds: BTreeSet<&str> = changes
            .iter()
            .filter(|c| c.breaking)
            .map(|c| c.kind.as_str())
            .collect();

        assert!(breaking_kinds.contains("additional_properties_restricted"), "{changes:?}");
        assert!(breaking_kinds.contains("oneOf_branch_removed"), "{changes:?}");
        assert!(breaking_kinds.contains("type_changed"), "{changes:?}");
        assert!(breaking_kinds.contains("enum_added"), "{changes:?}");
        assert!(breaking_kinds.contains("allOf_branch_added"), "{changes:?}");
        assert!(breaking_kinds.contains("definition_removed"), "{changes:?}");

        // Check `additionalProperties` object recursion + `type` added/removed + `properties` removed.
        let old2 = serde_json::json!({
            "additionalProperties": { "type": "string" },
            "properties": { "keep": {} }
        });
        let new2 = serde_json::json!({
            "additionalProperties": { "type": "number" },
            "type": "object"
        });
        let changes2 = diff_json_schemas("ap.schema.json", &old2, &new2);
        let kinds2: BTreeSet<&str> = changes2.iter().filter(|c| c.breaking).map(|c| c.kind.as_str()).collect();
        assert!(kinds2.contains("type_changed"), "{changes2:?}");
        assert!(kinds2.contains("type_added"), "{changes2:?}");
        assert!(kinds2.contains("property_removed"), "{changes2:?}");
    }

    #[test]
    fn matches_schema_filter_requires_json_for_directory_prefixes() {
        let dir_filters = vec!["schemas".to_owned()];
        assert!(matches_schema_filter("schemas/order.json", &dir_filters));
        assert!(matches_schema_filter("schemas/nested/v1.schema.json", &dir_filters));
        assert!(!matches_schema_filter("schemas/README.md", &dir_filters));
        assert!(!matches_schema_filter("schemas_other/order.json", &dir_filters));

        // Exact file path match still works.
        let exact = vec!["custom/schema.txt".to_owned()];
        assert!(matches_schema_filter("custom/schema.txt", &exact));
    }

    #[test]
    fn commit_msg_handles_one_line_conventional_subject_empty_body_verbose_scissors_and_stale_strip() {
        // 1. One-line conventional commit subject MUST get a blank line before Lattice-Receipt!
        let one_line = "feat: add guard\n";
        let with_trailer = upsert_receipt_trailer(one_line, "aaaa", "1111222233334444");
        assert_eq!(
            with_trailer,
            "feat: add guard\n\nLattice-Receipt: aaaa:111122223333\n"
        );

        // 2. Real existing trailer block after blank line does NOT insert an extra blank line.
        let existing_trailer = "feat: add guard\n\nSigned-off-by: Dev <dev@example.invalid>\n";
        let appended = upsert_receipt_trailer(existing_trailer, "aaaa", "1111222233334444");
        assert_eq!(
            appended,
            "feat: add guard\n\nSigned-off-by: Dev <dev@example.invalid>\nLattice-Receipt: aaaa:111122223333\n"
        );

        // 3. Empty body (interactive `git commit` with only comments) skips inserting trailer.
        let interactive = "\n# Please enter the commit message.\n# Changes to be committed:\n";
        assert_eq!(
            upsert_receipt_trailer(interactive, "aaaa", "1111222233334444"),
            interactive
        );

        // 4. `git commit -v` with scissors places trailer BEFORE the `# Please enter` comments.
        let verbose = "fix: harden daemon\n\n# Please enter the commit message.\n# ------------------------ >8 ------------------------\ndiff --git a/foo b/foo\n";
        let verbose_out = upsert_receipt_trailer(verbose, "bbbb", "abcdef1234567890");
        assert!(
            verbose_out.starts_with(
                "fix: harden daemon\n\nLattice-Receipt: bbbb:abcdef123456\n\n# Please enter"
            ),
            "unexpected verbose commit-msg layout:\n{verbose_out}"
        );

        // 5. Stale trailer stripping when amending with new tree OID and no matching receipt.
        let amended = "feat: old commit\n\nLattice-Receipt: oldtree:111122223333\n\n# Please enter\n";
        let stripped = strip_stale_receipt_trailers(amended, "newtree");
        assert!(!stripped.contains("Lattice-Receipt:"));
        assert!(stripped.contains("feat: old commit\n\n# Please enter\n"));
        // Matching tree OID is preserved.
        assert_eq!(strip_stale_receipt_trailers(amended, "oldtree"), amended);
    }

    #[test]
    fn claim_fence_session_without_scopes_is_inactive_with_diagnostic_note() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut init = Command::new("git");
        apply_git_env(&mut init, &BTreeMap::new());
        assert!(init.arg("-C").arg(dir.path()).args(["init", "-q"]).status().unwrap().success());
        fs::write(dir.path().join("foo.rs"), "fn a() {}\n").unwrap();
        let mut add = Command::new("git");
        apply_git_env(&mut add, &BTreeMap::new());
        assert!(add.arg("-C").arg(dir.path()).args(["add", "foo.rs"]).status().unwrap().success());

        let mut caller_env = BTreeMap::new();
        caller_env.insert("KILN_SESSION_ID".to_owned(), "sess-no-scopes".to_owned());

        let report = evaluate_claim_fence_with_env(
            &PreCommitClaimFenceArgs {
                repo: Some(dir.path().to_path_buf()),
                session: None,
                scopes: Vec::new(),
                json: true,
            },
            &caller_env,
            &BTreeMap::new(),
        )
        .expect("evaluate_claim_fence_with_env");

        assert!(!report.active);
        assert!(report.passed);
        assert_eq!(report.session.as_deref(), Some("sess-no-scopes"));
        assert!(
            report
                .note
                .as_deref()
                .is_some_and(|n| n.contains("KILN_SESSION_ID set without KILN_CLAIM_SCOPES"))
        );
    }
}
