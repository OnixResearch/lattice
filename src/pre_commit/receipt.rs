use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

use super::*;
use crate::orchestration::workflow_revision;
use crate::pre_commit_cas::SharedPreCommitCas;
use crate::pre_commit_cas::export_shared_cas_bundle;
use crate::pre_commit_cas::import_shared_cas_bundle_value;
use crate::pre_commit_cas::resolve_shared_cas_dir;
use crate::pre_commit_mesh::AspenOptions;
use crate::pre_commit_mesh::LATTICE_TRUSTED_PUBKEYS_ENV;
use crate::pre_commit_mesh::PRE_COMMIT_CAS_PULL_SCHEMA;
use crate::pre_commit_mesh::PreCommitCasPullArgs;
use crate::pre_commit_mesh::PreCommitCasShareArgs;
use crate::pre_commit_mesh::SignedReceiptInput;
use crate::pre_commit_mesh::pull_cas_bundle;
use crate::pre_commit_mesh::resolve_effective_trusted_pubkeys;
use crate::pre_commit_mesh::run_cas_share_with_bundle;
use crate::pre_commit_mesh::sign_proof_payload_with_options;
use crate::pre_commit_mesh::unwrap_signed_cas_bundle_value;
use crate::pre_commit_mesh::verify_signed_receipt_payload;
use crate::shift_left::load_workflow_from_nickel_file;

pub(super) fn resolve_head_tree_oid(repo_root: &Path, explicit: Option<&str>) -> Result<String, String> {
    if let Some(tree) = explicit {
        let trimmed = tree.trim();
        if trimmed.is_empty()
            || trimmed.contains('/')
            || trimmed.contains('\\')
            || trimmed.contains("..")
            || !trimmed.chars().all(|c| c.is_ascii_hexdigit())
        {
            return Err(format!("invalid --tree OID '{tree}'"));
        }
        return Ok(trimmed.to_owned());
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "--verify", "HEAD^{tree}"])
        .output()
        .map_err(|error| format!("failed to resolve HEAD^{{tree}}: {error}"))?;
    if !out.status.success() {
        return Err(format!("git rev-parse HEAD^{{tree}} failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

pub(super) fn emit_verify_receipt_report(as_json: bool, report: &PreCommitVerifyReceiptReport) -> Result<(), String> {
    if as_json {
        let text = serde_json::to_string_pretty(report)
            .map_err(|error| format!("failed to serialize verify-receipt JSON: {error}"))?;
        println!("{text}");
        return Ok(());
    }
    if report.verified {
        println!(
            "lattice pre-commit verify-receipt: PASS (tree={}, age={}s, passed_nodes={})",
            report.tree_oid,
            report.age_secs.unwrap_or(0),
            report.passed_nodes.len()
        );
    } else {
        eprintln!(
            "lattice pre-commit verify-receipt: FAIL (tree={}): {}",
            report.tree_oid,
            report.reason.as_deref().unwrap_or("receipt verification failed")
        );
    }
    Ok(())
}

pub(super) fn verify_receipt_failure(
    as_json: bool,
    tree_oid: String,
    receipt_path: &Path,
    age_secs: Option<u64>,
    passed_nodes: Vec<String>,
    skipped_nodes: Vec<String>,
    signed: bool,
    signer_pubkey_hex: Option<String>,
    bao_root_blake3: Option<String>,
    reason: String,
) -> Result<bool, String> {
    let report = PreCommitVerifyReceiptReport {
        schema: PRE_COMMIT_VERIFY_RECEIPT_SCHEMA,
        verified: false,
        tree_oid,
        receipt_path: receipt_path.display().to_string(),
        age_secs,
        reason: Some(reason),
        passed_nodes,
        skipped_nodes,
        signed,
        signature_verified: false,
        signer_pubkey_hex,
        bao_root_blake3,
    };
    emit_verify_receipt_report(as_json, &report)?;
    Ok(false)
}

pub(super) struct VerifyReceiptInput<'a> {
    repo: Option<&'a Path>,
    tree: Option<&'a str>,
    gates: &'a [String],
    max_age_secs: u64,
    cache_dir: Option<&'a Path>,
    workflow: Option<&'a Path>,
    shared_cas: Option<&'a Path>,
    no_shared_cas: bool,
    require_signed: bool,
    trusted_pubkeys: &'a [String],
    verify_aspen: bool,
    aspen_opts: &'a AspenOptions,
}

pub(super) struct VerifiedReceiptOutcome {
    verified: bool,
    tree_oid: String,
    workflow_path: String,
    workflow_revision: String,
    receipt_path: PathBuf,
    age_secs: Option<u64>,
    reason: Option<String>,
    passed_nodes: Vec<String>,
    skipped_nodes: Vec<String>,
    signed: bool,
    signature_verified: bool,
    signer_pubkey_hex: Option<String>,
    bao_root_blake3: Option<String>,
}

/// Compute canonical `blake3:<64hex>` proof attestation over
/// `(tree_oid, workflow_path, workflow_revision, sorted passed_nodes)`.
#[must_use]
pub fn compute_proof_attest_blake3(
    tree_oid: &str,
    workflow_path: &str,
    workflow_revision: &str,
    passed_nodes: &[String],
) -> String {
    let mut canonical_nodes: Vec<&str> = passed_nodes.iter().map(String::as_str).collect();
    canonical_nodes.sort_unstable();
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"lattice.pre-commit-proof-attest.v1\0");
    hasher.update(tree_oid.trim().as_bytes());
    hasher.update(b"\0");
    hasher.update(workflow_path.trim().trim_start_matches("./").as_bytes());
    hasher.update(b"\0");
    hasher.update(workflow_revision.trim().as_bytes());
    hasher.update(b"\0");
    for node in canonical_nodes {
        hasher.update(node.as_bytes());
        hasher.update(b"\0");
    }
    format!("blake3:{}", hasher.finalize().to_hex())
}

pub(super) fn read_regular_nofollow_string(path: &Path) -> std::io::Result<String> {
    use std::io::Read as _;
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = opts.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        ));
    }
    let mut content = String::new();
    file.read_to_string(&mut content)?;
    Ok(content)
}

struct VerifySingleReceiptCtx<'a> {
    tree_oid: &'a str,
    expected_workflow_path: &'a str,
    target_wf_err: Option<&'a str>,
    expected_rev: &'a str,
    input: &'a VerifyReceiptInput<'a>,
    effective_trusted_pubkeys: &'a [String],
    must_be_signed: bool,
}

fn verify_single_receipt_path(receipt_path: &Path, ctx: &VerifySingleReceiptCtx<'_>) -> VerifiedReceiptOutcome {
    let VerifySingleReceiptCtx {
        tree_oid,
        expected_workflow_path,
        target_wf_err,
        expected_rev,
        input,
        effective_trusted_pubkeys,
        must_be_signed,
    } = *ctx;
    let fail_with = |age_secs: Option<u64>,
                     passed_nodes: Vec<String>,
                     skipped_nodes: Vec<String>,
                     wf_rev: String,
                     reason: String| {
        VerifiedReceiptOutcome {
            verified: false,
            tree_oid: tree_oid.to_owned(),
            workflow_path: expected_workflow_path.to_owned(),
            workflow_revision: wf_rev,
            receipt_path: receipt_path.to_path_buf(),
            age_secs,
            reason: Some(reason),
            passed_nodes,
            skipped_nodes,
            signed: false,
            signature_verified: false,
            signer_pubkey_hex: None,
            bao_root_blake3: None,
        }
    };

    if !receipt_path.is_file() {
        return fail_with(
            None,
            Vec::new(),
            Vec::new(),
            expected_rev.to_owned(),
            format!("receipt not found at {}", receipt_path.display()),
        );
    }

    let raw = match read_regular_nofollow_string(receipt_path) {
        Ok(text) => text,
        Err(error) => {
            return fail_with(
                None,
                Vec::new(),
                Vec::new(),
                expected_rev.to_owned(),
                format!("failed to read receipt: {error}"),
            );
        }
    };
    let receipt: PreCommitReceipt = match serde_json::from_str(&raw) {
        Ok(parsed) => parsed,
        Err(error) => {
            return fail_with(
                None,
                Vec::new(),
                Vec::new(),
                expected_rev.to_owned(),
                format!("invalid receipt JSON: {error}"),
            );
        }
    };

    if receipt.schema != PRE_COMMIT_RECEIPT_SCHEMA {
        return fail_with(
            None,
            receipt.passed_nodes,
            receipt.skipped_nodes,
            receipt.workflow_revision,
            format!("unexpected receipt schema '{}'", receipt.schema),
        );
    }
    if receipt.tree_oid != tree_oid {
        return fail_with(
            None,
            receipt.passed_nodes,
            receipt.skipped_nodes,
            receipt.workflow_revision,
            format!("receipt tree_oid '{}' does not match requested tree", receipt.tree_oid),
        );
    }
    if !receipt.succeeded {
        return fail_with(
            None,
            receipt.passed_nodes,
            receipt.skipped_nodes,
            receipt.workflow_revision,
            "receipt indicates pre-commit workflow did not succeed".to_owned(),
        );
    }
    if !receipt.strict {
        return fail_with(
            None,
            receipt.passed_nodes,
            receipt.skipped_nodes,
            receipt.workflow_revision,
            "receipt was generated without strict validation (--no-strict)".to_owned(),
        );
    }
    if !receipt.run_sim {
        return fail_with(
            None,
            receipt.passed_nodes,
            receipt.skipped_nodes,
            receipt.workflow_revision,
            "receipt was generated without branch simulation (--no-sim)".to_owned(),
        );
    }
    if !receipt.worktree_clean {
        return fail_with(
            None,
            receipt.passed_nodes,
            receipt.skipped_nodes,
            receipt.workflow_revision,
            "receipt was generated against a dirty working tree in a checked scope".to_owned(),
        );
    }

    let now_secs = current_epoch_secs();
    if receipt.timestamp_epoch_secs > now_secs.saturating_add(RECEIPT_FUTURE_SKEW_SECS) {
        return fail_with(
            None,
            receipt.passed_nodes,
            receipt.skipped_nodes,
            receipt.workflow_revision,
            "receipt timestamp is in the future".to_owned(),
        );
    }
    let age_secs = now_secs.saturating_sub(receipt.timestamp_epoch_secs);
    if age_secs > input.max_age_secs {
        return fail_with(
            Some(age_secs),
            receipt.passed_nodes,
            receipt.skipped_nodes,
            receipt.workflow_revision,
            format!("receipt expired: age {}s exceeds max_age_secs {}s", age_secs, input.max_age_secs),
        );
    }

    let receipt_workflow_path = receipt.workflow_path.trim().trim_start_matches("./");
    if receipt_workflow_path != expected_workflow_path {
        return fail_with(
            Some(age_secs),
            receipt.passed_nodes,
            receipt.skipped_nodes,
            receipt.workflow_revision,
            format!(
                "receipt workflow_path '{}' does not match expected '{}'",
                receipt.workflow_path, expected_workflow_path
            ),
        );
    }

    if let Some(error) = target_wf_err {
        return fail_with(
            Some(age_secs),
            receipt.passed_nodes,
            receipt.skipped_nodes,
            receipt.workflow_revision,
            format!("failed to load target workflow '{expected_workflow_path}': {error}"),
        );
    }
    if expected_rev.is_empty() || expected_rev != receipt.workflow_revision {
        return fail_with(
            Some(age_secs),
            receipt.passed_nodes,
            receipt.skipped_nodes,
            receipt.workflow_revision.clone(),
            format!("workflow_revision drift: receipt '{}' != target tree '{expected_rev}'", receipt.workflow_revision),
        );
    }

    for gate in input.gates {
        if !receipt.passed_nodes.iter().any(|node| node == gate) {
            return fail_with(
                Some(age_secs),
                receipt.passed_nodes,
                receipt.skipped_nodes,
                receipt.workflow_revision,
                format!("required gate '{gate}' not present in receipt passed_nodes"),
            );
        }
    }

    // Cryptographic signature verification: ALWAYS verify fail-closed whenever signature metadata
    // is present on the receipt, and fail closed on unsigned receipts when `--require-signed`,
    // `--trusted-pubkey`, or `--verify-aspen` is requested.
    let has_any_sig = receipt.signature_alg.is_some()
        || receipt.signer_pubkey_hex.is_some()
        || receipt.ed25519_signature_hex.is_some()
        || receipt.bao_root_blake3.is_some()
        || receipt.signed_at_epoch_secs.is_some()
        || receipt.aspen_signed_path.is_some();

    let (signed, signature_verified, signer_pubkey_hex, bao_root_blake3) = if has_any_sig {
        let (Some(sig_alg), Some(pubkey_hex), Some(sig_hex), Some(bao_root), Some(signed_at)) = (
            receipt.signature_alg.clone(),
            receipt.signer_pubkey_hex.clone(),
            receipt.ed25519_signature_hex.clone(),
            receipt.bao_root_blake3.clone(),
            receipt.signed_at_epoch_secs,
        ) else {
            return fail_with(
                Some(age_secs),
                receipt.passed_nodes,
                receipt.skipped_nodes,
                receipt.workflow_revision,
                "receipt contains incomplete cryptographic signature metadata".to_owned(),
            );
        };
        if receipt.timestamp_epoch_secs != signed_at {
            return VerifiedReceiptOutcome {
                verified: false,
                tree_oid: tree_oid.to_owned(),
                workflow_path: expected_workflow_path.to_owned(),
                workflow_revision: receipt.workflow_revision,
                receipt_path: receipt_path.to_path_buf(),
                age_secs: Some(age_secs),
                reason: Some(
                    "receipt timestamp_epoch_secs does not match signed_at_epoch_secs (tampered timestamp)".to_owned(),
                ),
                passed_nodes: receipt.passed_nodes,
                skipped_nodes: receipt.skipped_nodes,
                signed: true,
                signature_verified: false,
                signer_pubkey_hex: Some(pubkey_hex),
                bao_root_blake3: Some(bao_root),
            };
        }
        let proof_blake3 = compute_proof_attest_blake3(
            &receipt.tree_oid,
            &receipt.workflow_path,
            &receipt.workflow_revision,
            &receipt.passed_nodes,
        );
        let sig_input = SignedReceiptInput {
            tree_oid: &receipt.tree_oid,
            workflow_path: &receipt.workflow_path,
            workflow_revision: &receipt.workflow_revision,
            succeeded: receipt.succeeded,
            strict: receipt.strict,
            run_sim: receipt.run_sim,
            worktree_clean: receipt.worktree_clean,
            passed_nodes: &receipt.passed_nodes,
            skipped_nodes: &receipt.skipped_nodes,
            timestamp_epoch_secs: receipt.timestamp_epoch_secs,
            proof_blake3: &proof_blake3,
            signed_at_epoch_secs: signed_at,
        };
        match verify_signed_receipt_payload(
            &sig_input,
            &sig_alg,
            &pubkey_hex,
            &sig_hex,
            &bao_root,
            receipt.aspen_signed_path.as_deref(),
            effective_trusted_pubkeys,
            input.verify_aspen,
            input.aspen_opts,
            None,
        ) {
            Ok(true) => (true, true, Some(pubkey_hex), Some(bao_root)),
            Ok(false) => {
                return VerifiedReceiptOutcome {
                    verified: false,
                    tree_oid: tree_oid.to_owned(),
                    workflow_path: expected_workflow_path.to_owned(),
                    workflow_revision: receipt.workflow_revision,
                    receipt_path: receipt_path.to_path_buf(),
                    age_secs: Some(age_secs),
                    reason: Some("receipt Ed25519/Aspen cryptographic signature verification failed".to_owned()),
                    passed_nodes: receipt.passed_nodes,
                    skipped_nodes: receipt.skipped_nodes,
                    signed: true,
                    signature_verified: false,
                    signer_pubkey_hex: Some(pubkey_hex),
                    bao_root_blake3: Some(bao_root),
                };
            }
            Err(error) => {
                return VerifiedReceiptOutcome {
                    verified: false,
                    tree_oid: tree_oid.to_owned(),
                    workflow_path: expected_workflow_path.to_owned(),
                    workflow_revision: receipt.workflow_revision,
                    receipt_path: receipt_path.to_path_buf(),
                    age_secs: Some(age_secs),
                    reason: Some(format!("receipt cryptographic verification error: {error}")),
                    passed_nodes: receipt.passed_nodes,
                    skipped_nodes: receipt.skipped_nodes,
                    signed: true,
                    signature_verified: false,
                    signer_pubkey_hex: Some(pubkey_hex),
                    bao_root_blake3: Some(bao_root),
                };
            }
        }
    } else if must_be_signed {
        return fail_with(
            Some(age_secs),
            receipt.passed_nodes,
            receipt.skipped_nodes,
            receipt.workflow_revision,
            "receipt is unsigned but cryptographic signature verification was required".to_owned(),
        );
    } else {
        (false, false, None, None)
    };

    VerifiedReceiptOutcome {
        verified: true,
        tree_oid: tree_oid.to_owned(),
        workflow_path: expected_workflow_path.to_owned(),
        workflow_revision: receipt.workflow_revision,
        receipt_path: receipt_path.to_path_buf(),
        age_secs: Some(age_secs),
        reason: None,
        passed_nodes: receipt.passed_nodes,
        skipped_nodes: receipt.skipped_nodes,
        signed,
        signature_verified,
        signer_pubkey_hex,
        bao_root_blake3,
    }
}

pub(super) fn verify_receipt_core(input: &VerifyReceiptInput<'_>) -> Result<VerifiedReceiptOutcome, String> {
    let repo_root = resolve_repo_root(input.repo)?;
    let tree_oid = resolve_head_tree_oid(&repo_root, input.tree)?;
    let cache_dir = resolve_pre_commit_cache_dir(&repo_root, input.cache_dir)?;

    let expected_target = classify_workflow_target(&repo_root, input.workflow);
    let expected_workflow_path = expected_target.display_path();
    let target_wf_res = match &expected_target {
        WorkflowTarget::RepoRelative(rel) => load_workflow_from_tree(&repo_root, &tree_oid, rel),
        WorkflowTarget::External(abs) => load_workflow_from_nickel_file(abs),
    };
    let expected_rev = target_wf_res
        .as_ref()
        .ok()
        .and_then(|wf| workflow_revision(wf).ok())
        .map(|rev| rev.content_hash.as_str().to_owned())
        .unwrap_or_default();
    let target_wf_err = target_wf_res.as_ref().err().map(String::as_str);

    let local_receipt_path = cache_dir.join("receipts").join(format!("{tree_oid}.json"));
    let local_matches_workflow = local_receipt_path.is_file()
        && read_regular_nofollow_string(&local_receipt_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<PreCommitReceipt>(&raw).ok())
            .is_some_and(|r| r.workflow_path.trim().trim_start_matches("./") == expected_workflow_path);

    let cas_candidate = resolve_shared_cas_dir(input.shared_cas, input.no_shared_cas, None)
        .map(SharedPreCommitCas::new)
        .and_then(|cas| {
            if !expected_rev.is_empty() {
                cas.get_keyed_receipt_path_if_exists(&tree_oid, &expected_workflow_path, &expected_rev)
            } else {
                cas.get_receipt_path_if_exists(&tree_oid)
            }
        });

    let must_be_signed = input.require_signed || !input.trusted_pubkeys.is_empty() || input.verify_aspen;
    let effective_trusted_pubkeys = if must_be_signed {
        let resolved =
            resolve_effective_trusted_pubkeys(input.trusted_pubkeys, None, None).map_err(|error| error.to_string())?;
        if resolved.is_empty() {
            let primary_path = if local_matches_workflow {
                local_receipt_path
            } else {
                cas_candidate.unwrap_or(local_receipt_path)
            };
            return Ok(VerifiedReceiptOutcome {
                verified: false,
                tree_oid,
                workflow_path: expected_workflow_path,
                workflow_revision: expected_rev,
                receipt_path: primary_path,
                age_secs: None,
                reason: Some(format!(
                    "cryptographic signature verification required (--require-signed / --verify-aspen) but no trusted Ed25519 keys are configured (pass --trusted-pubkey, set {LATTICE_TRUSTED_PUBKEYS_ENV}, or initialize a local host signing key)"
                )),
                passed_nodes: Vec::new(),
                skipped_nodes: Vec::new(),
                signed: false,
                signature_verified: false,
                signer_pubkey_hex: None,
                bao_root_blake3: None,
            });
        }
        resolved
    } else {
        Vec::new()
    };

    let verify_ctx = VerifySingleReceiptCtx {
        tree_oid: &tree_oid,
        expected_workflow_path: &expected_workflow_path,
        target_wf_err,
        expected_rev: &expected_rev,
        input,
        effective_trusted_pubkeys: &effective_trusted_pubkeys,
        must_be_signed,
    };

    if local_matches_workflow {
        let local_outcome = verify_single_receipt_path(&local_receipt_path, &verify_ctx);
        if local_outcome.verified {
            return Ok(local_outcome);
        }
        if let Some(cas_path) = cas_candidate.as_deref()
            && cas_path != local_receipt_path
        {
            let cas_outcome = verify_single_receipt_path(cas_path, &verify_ctx);
            if cas_outcome.verified {
                return Ok(cas_outcome);
            }
        }
        return Ok(local_outcome);
    }

    if let Some(cas_path) = cas_candidate.as_deref() {
        return Ok(verify_single_receipt_path(cas_path, &verify_ctx));
    }

    Ok(verify_single_receipt_path(&local_receipt_path, &verify_ctx))
}

pub(super) fn run_verify_receipt(
    args: &PreCommitVerifyReceiptArgs,
    fallback_repo: Option<&Path>,
    fallback_cache_dir: Option<&Path>,
    fallback_workflow: Option<&Path>,
    fallback_shared_cas: Option<&Path>,
    parent_no_shared_cas: bool,
    parent_json: bool,
) -> Result<bool, String> {
    let as_json = args.json || parent_json;
    let aspen_opts = AspenOptions::from_cli_and_env(
        args.aspen_key.as_deref(),
        args.aspen_key_ledger.as_deref(),
        args.aspen_trust_root.as_deref(),
        args.aspen_signer.as_deref(),
        None,
    );
    let outcome = verify_receipt_core(&VerifyReceiptInput {
        repo: args.repo.as_deref().or(fallback_repo),
        tree: args.tree.as_deref(),
        gates: &args.gates,
        max_age_secs: args.max_age_secs,
        cache_dir: args.cache_dir.as_deref().or(fallback_cache_dir),
        workflow: args.workflow.as_deref().or(fallback_workflow),
        shared_cas: args.shared_cas.as_deref().or(fallback_shared_cas),
        no_shared_cas: args.no_shared_cas || parent_no_shared_cas,
        require_signed: args.require_signed,
        trusted_pubkeys: &args.trusted_pubkeys,
        verify_aspen: args.verify_aspen,
        aspen_opts: &aspen_opts,
    })?;

    if !outcome.verified {
        return verify_receipt_failure(
            as_json,
            outcome.tree_oid,
            &outcome.receipt_path,
            outcome.age_secs,
            outcome.passed_nodes,
            outcome.skipped_nodes,
            outcome.signed,
            outcome.signer_pubkey_hex,
            outcome.bao_root_blake3,
            outcome.reason.unwrap_or_else(|| "receipt verification failed".to_owned()),
        );
    }

    let report = PreCommitVerifyReceiptReport {
        schema: PRE_COMMIT_VERIFY_RECEIPT_SCHEMA,
        verified: true,
        tree_oid: outcome.tree_oid,
        receipt_path: outcome.receipt_path.display().to_string(),
        age_secs: outcome.age_secs,
        reason: None,
        passed_nodes: outcome.passed_nodes,
        skipped_nodes: outcome.skipped_nodes,
        signed: outcome.signed,
        signature_verified: outcome.signature_verified,
        signer_pubkey_hex: outcome.signer_pubkey_hex,
        bao_root_blake3: outcome.bao_root_blake3,
    };
    emit_verify_receipt_report(as_json, &report)?;
    Ok(true)
}

pub(super) fn run_proof_attest(
    args: &PreCommitProofAttestArgs,
    fallback_repo: Option<&Path>,
    fallback_cache_dir: Option<&Path>,
    fallback_workflow: Option<&Path>,
    fallback_shared_cas: Option<&Path>,
    parent_no_shared_cas: bool,
    parent_json: bool,
) -> Result<bool, String> {
    let as_json = args.json || parent_json;
    let aspen_opts = AspenOptions::from_cli_and_env(
        args.aspen_key.as_deref(),
        args.aspen_key_ledger.as_deref(),
        args.aspen_trust_root.as_deref(),
        args.aspen_signer.as_deref(),
        None,
    );
    let outcome = verify_receipt_core(&VerifyReceiptInput {
        repo: args.repo.as_deref().or(fallback_repo),
        tree: args.tree.as_deref(),
        gates: &args.gates,
        max_age_secs: args.max_age_secs,
        cache_dir: args.cache_dir.as_deref().or(fallback_cache_dir),
        workflow: args.workflow.as_deref().or(fallback_workflow),
        shared_cas: args.shared_cas.as_deref().or(fallback_shared_cas),
        no_shared_cas: args.no_shared_cas || parent_no_shared_cas,
        require_signed: args.require_signed,
        trusted_pubkeys: &args.trusted_pubkeys,
        verify_aspen: args.verify_aspen,
        aspen_opts: &aspen_opts,
    })?;

    let proof_blake3 = outcome.verified.then(|| {
        compute_proof_attest_blake3(
            &outcome.tree_oid,
            &outcome.workflow_path,
            &outcome.workflow_revision,
            &outcome.passed_nodes,
        )
    });

    let want_aspen_sign = args.aspen_sign || std::env::var("LATTICE_ASPEN_SIGN").is_ok_and(|v| env_str_truthy(&v));
    let want_sign = args.sign
        || want_aspen_sign
        || args.key.is_some()
        || std::env::var("LATTICE_SIGN_RECEIPTS").is_ok_and(|v| env_str_truthy(&v));

    let signed_envelope = if let Some(proof_hash) = proof_blake3.as_deref()
        && want_sign
    {
        let aspen_out_dir = outcome
            .receipt_path
            .parent()
            .and_then(Path::parent)
            .map(|store_dir| store_dir.join("aspen-receipts"));
        let env = sign_proof_payload_with_options(
            &outcome.tree_oid,
            &outcome.workflow_path,
            &outcome.workflow_revision,
            &outcome.passed_nodes,
            proof_hash,
            args.key.as_deref(),
            want_aspen_sign,
            aspen_out_dir.as_deref(),
            &aspen_opts,
            None,
        )
        .map_err(|error| format!("failed to sign proof attestation: {error}"))?;
        Some(env)
    } else {
        None
    };

    let report = PreCommitProofAttestReport {
        schema: PRE_COMMIT_PROOF_ATTEST_SCHEMA.to_owned(),
        verified: outcome.verified,
        tree_oid: outcome.tree_oid,
        workflow_path: outcome.workflow_path,
        workflow_revision: outcome.workflow_revision,
        proof_blake3,
        passed_nodes: outcome.passed_nodes,
        skipped_nodes: outcome.skipped_nodes,
        receipt_path: outcome.receipt_path.display().to_string(),
        age_secs: outcome.age_secs,
        reason: outcome.reason,
        signed_envelope,
    };

    if as_json {
        let text = serde_json::to_string_pretty(&report)
            .map_err(|error| format!("failed to serialize proof-attest JSON: {error}"))?;
        println!("{text}");
    } else if report.verified {
        let sig_note = match &report.signed_envelope {
            Some(env) => format!(
                ", signed={} ({})",
                env.signature_alg,
                &env.signer_pubkey_hex[..env.signer_pubkey_hex.len().min(12)]
            ),
            None => String::new(),
        };
        println!(
            "lattice pre-commit proof-attest: PASS (tree={}, proof={}, passed_nodes={}{sig_note})",
            report.tree_oid,
            report.proof_blake3.as_deref().unwrap_or(""),
            report.passed_nodes.len()
        );
    } else {
        eprintln!(
            "lattice pre-commit proof-attest: FAIL (tree={}): {}",
            report.tree_oid,
            report.reason.as_deref().unwrap_or("proof attestation failed")
        );
    }

    Ok(report.verified)
}

pub(super) fn run_cas_share_command(
    args: &PreCommitCasShareArgs,
    fallback_shared_cas: Option<&Path>,
    parent_json: bool,
) -> Result<bool, String> {
    let mut forwarded = args.clone();
    forwarded.json = forwarded.json || parent_json;

    let resolved_cas = resolve_shared_cas_dir(args.cas_dir.as_deref().or(fallback_shared_cas), false, None);
    if forwarded.cas_dir.is_none() {
        forwarded.cas_dir = resolved_cas.clone();
    }

    let bundle_path = match &args.bundle {
        Some(existing) => existing.clone(),
        None => {
            let cas_dir = resolved_cas
                .ok_or_else(|| "unable to resolve shared CAS directory (pass --cas-dir or --bundle)".to_owned())?;
            let out_path = args.out.clone().unwrap_or_else(|| cas_dir.join("bundles").join("shared-cas-bundle.json"));
            export_shared_cas_bundle(&cas_dir, &out_path)?;
            out_path
        }
    };

    run_cas_share_with_bundle(&forwarded, &bundle_path)
        .map(|code| code == 0)
        .map_err(|error| error.to_string())
}

pub(super) fn run_cas_pull_command(
    args: &PreCommitCasPullArgs,
    fallback_shared_cas: Option<&Path>,
    parent_json: bool,
) -> Result<bool, String> {
    let as_json = args.json || parent_json;
    let cas_dir = resolve_shared_cas_dir(args.cas_dir.as_deref().or(fallback_shared_cas), false, None)
        .ok_or_else(|| "unable to resolve shared CAS directory (pass --cas-dir)".to_owned())?;

    let mut forwarded = args.clone();
    forwarded.json = as_json;
    if forwarded.cas_dir.is_none() {
        forwarded.cas_dir = Some(cas_dir.clone());
    }

    let (bundle_path, verification) = pull_cas_bundle(&forwarded).map_err(|error| error.to_string())?;

    let import = if args.range.is_none() {
        let inner_bundle = unwrap_signed_cas_bundle_value(&bundle_path).map_err(|error| error.to_string())?;
        Some(import_shared_cas_bundle_value(&cas_dir, &bundle_path, inner_bundle)?)
    } else {
        None
    };

    if as_json {
        let report = PreCommitCasPullReport {
            schema: PRE_COMMIT_CAS_PULL_SCHEMA,
            cas_dir: cas_dir.display().to_string(),
            verification,
            import,
        };
        let text = serde_json::to_string_pretty(&report)
            .map_err(|error| format!("failed to serialize cas-pull JSON: {error}"))?;
        println!("{text}");
    } else if let Some(imp) = import {
        println!(
            "lattice pre-commit cas-pull: PASS (bao={}, signed={}, imported {} node(s), {} receipt(s) into {})",
            &verification.bao_root_blake3[..verification.bao_root_blake3.len().min(16)],
            verification.signed,
            imp.imported_nodes,
            imp.imported_receipts,
            imp.cas_dir
        );
    } else {
        println!(
            "lattice pre-commit cas-pull: PASS (range slice {} bytes, bao={}, signed={})",
            verification.total_bytes,
            &verification.bao_root_blake3[..verification.bao_root_blake3.len().min(16)],
            verification.signed
        );
    }

    Ok(true)
}
