//! `mantle.vcs.wasm-pack-recipe.v1` locked import-free WASM Operation-Pack commit contract.
//!
//! Enforces strict `b3:<64 lowercase hex>` content-locked pack references targeting
//! `lattice:operation-pack/operation@1.0.0`, zero ambient host imports, and byte-identical
//! `x86_64-linux` / `aarch64-linux` output tree replay parity.

// r[impl derive.lattice.wasm_pack_recipe]

use serde::Deserialize;
use serde::Serialize;

pub const WASM_PACK_RECIPE_SCHEMA: &str = "mantle.vcs.wasm-pack-recipe.v1";
pub const WASM_PACK_PARITY_RECEIPT_SCHEMA: &str = "mantle.vcs.wasm-pack-parity-receipt.v1";
pub const OPERATION_PACK_WORLD_REF: &str = "lattice:operation-pack/operation@1.0.0";
pub const ARCH_X86_64_LINUX: &str = "x86_64-linux";
pub const ARCH_AARCH64_LINUX: &str = "aarch64-linux";

const RECIPE_DIGEST_DOMAIN: &[u8] = b"mantle.vcs.wasm-pack-recipe.v1:digest";
const PARITY_RECEIPT_DOMAIN: &[u8] = b"mantle.vcs.wasm-pack-parity-receipt.v1:digest";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WasmPackFlavor {
    EgglogRewrite,
    PijulResidual,
    CairnCheck,
    CustomLocked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WasmCommitPackRecipeV1 {
    pub schema: String,
    pub pack_id: String,
    pub flavor: WasmPackFlavor,
    pub world_ref: String,
    pub locked_pack_identity: String,
    pub component_content_id: String,
    pub lock_identity: String,
    pub parent_tree_id: String,
    pub typed_args_digest: String,
    pub guest_method: String,
    pub declared_imports: Vec<String>,
    pub observed_imports: Vec<String>,
    pub expected_output_tree_id: Option<String>,
}

/// Observed execution receipt from one host architecture (`x86_64-linux` or `aarch64-linux`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchReplayExecution {
    pub arch: String,
    pub host: String,
    pub output_tree_id: String,
    pub receipt_digest: String,
    pub observed_imports: Vec<String>,
}

/// Verified cross-architecture parity receipt proving byte-identical deterministic replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CrossArchParityReceipt {
    pub schema: String,
    pub recipe_digest: String,
    pub locked_pack_identity: String,
    pub flavor: WasmPackFlavor,
    pub x86_64_host: String,
    pub aarch64_host: String,
    pub output_tree_id: String,
    pub x86_64_receipt_digest: String,
    pub aarch64_receipt_digest: String,
    pub parity_digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WasmCommitPackError {
    UnsupportedSchema(String),
    UnsupportedWorld(String),
    EmptyField(&'static str),
    UnlockedPackReference {
        field: &'static str,
        value: String,
    },
    AmbientHostImportsDetected {
        source: &'static str,
        imports: Vec<String>,
    },
    InvalidArchitecture {
        expected: &'static str,
        observed: String,
    },
    CrossArchOutputDivergence {
        x86_64_tree_id: String,
        aarch64_tree_id: String,
    },
    CrossArchReceiptDivergence {
        x86_64_receipt_digest: String,
        aarch64_receipt_digest: String,
    },
    ExpectedOutputMismatch {
        expected: String,
        observed: String,
    },
}

impl std::fmt::Display for WasmCommitPackError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedSchema(schema) => write!(formatter, "unsupported wasm commit pack schema: {schema}"),
            Self::UnsupportedWorld(world) => {
                write!(formatter, "unsupported operation-pack world (expected {OPERATION_PACK_WORLD_REF}): {world}")
            }
            Self::EmptyField(field) => write!(formatter, "required wasm commit pack field `{field}` is empty"),
            Self::UnlockedPackReference { field, value } => {
                write!(formatter, "unlocked or malformed b3:<64 hex> identity in `{field}`: {value}")
            }
            Self::AmbientHostImportsDetected { source, imports } => {
                write!(formatter, "ambient host imports prohibited in {source}: {}", imports.join(", "))
            }
            Self::InvalidArchitecture { expected, observed } => {
                write!(formatter, "unexpected replay architecture: expected `{expected}`, observed `{observed}`")
            }
            Self::CrossArchOutputDivergence {
                x86_64_tree_id,
                aarch64_tree_id,
            } => write!(
                formatter,
                "cross-arch WASM commit replay diverged: x86_64={x86_64_tree_id}, aarch64={aarch64_tree_id}"
            ),
            Self::CrossArchReceiptDivergence {
                x86_64_receipt_digest,
                aarch64_receipt_digest,
            } => write!(
                formatter,
                "cross-arch WASM receipt digest diverged: x86_64={x86_64_receipt_digest}, aarch64={aarch64_receipt_digest}"
            ),
            Self::ExpectedOutputMismatch { expected, observed } => {
                write!(formatter, "replay output_tree_id mismatch: expected {expected}, observed {observed}")
            }
        }
    }
}

impl std::error::Error for WasmCommitPackError {}

fn is_locked_b3_identity(value: &str) -> bool {
    let Some(hex_part) = value.strip_prefix("b3:") else {
        return false;
    };
    hex_part.len() == 64 && hex_part.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn require_locked_b3(field: &'static str, value: &str) -> Result<(), WasmCommitPackError> {
    if !is_locked_b3_identity(value) {
        return Err(WasmCommitPackError::UnlockedPackReference {
            field,
            value: value.to_string(),
        });
    }
    Ok(())
}

fn flavor_label(flavor: WasmPackFlavor) -> &'static str {
    match flavor {
        WasmPackFlavor::EgglogRewrite => "egglog_rewrite",
        WasmPackFlavor::PijulResidual => "pijul_residual",
        WasmPackFlavor::CairnCheck => "cairn_check",
        WasmPackFlavor::CustomLocked => "custom_locked",
    }
}

impl WasmCommitPackRecipeV1 {
    /// Validates locked content-addressed identities, canonical world target, and zero ambient imports.
    pub fn validate(&self) -> Result<(), WasmCommitPackError> {
        if self.schema != WASM_PACK_RECIPE_SCHEMA {
            return Err(WasmCommitPackError::UnsupportedSchema(self.schema.clone()));
        }
        if self.pack_id.trim().is_empty() {
            return Err(WasmCommitPackError::EmptyField("pack_id"));
        }
        if self.world_ref != OPERATION_PACK_WORLD_REF {
            return Err(WasmCommitPackError::UnsupportedWorld(self.world_ref.clone()));
        }
        if self.guest_method.trim().is_empty() {
            return Err(WasmCommitPackError::EmptyField("guest_method"));
        }

        require_locked_b3("locked_pack_identity", &self.locked_pack_identity)?;
        require_locked_b3("component_content_id", &self.component_content_id)?;
        require_locked_b3("lock_identity", &self.lock_identity)?;
        require_locked_b3("parent_tree_id", &self.parent_tree_id)?;
        require_locked_b3("typed_args_digest", &self.typed_args_digest)?;
        if let Some(expected) = &self.expected_output_tree_id {
            require_locked_b3("expected_output_tree_id", expected)?;
        }

        if !self.declared_imports.is_empty() {
            return Err(WasmCommitPackError::AmbientHostImportsDetected {
                source: "recipe.declared_imports",
                imports: self.declared_imports.clone(),
            });
        }
        if !self.observed_imports.is_empty() {
            return Err(WasmCommitPackError::AmbientHostImportsDetected {
                source: "recipe.observed_imports",
                imports: self.observed_imports.clone(),
            });
        }

        Ok(())
    }

    /// Computes a canonical domain-separated `b3:<64 hex>` digest over the validated recipe.
    pub fn recipe_digest(&self) -> Result<String, WasmCommitPackError> {
        self.validate()?;
        let mut hasher = blake3::Hasher::new();
        hasher.update(RECIPE_DIGEST_DOMAIN);
        for field in [
            self.schema.as_str(),
            self.pack_id.as_str(),
            flavor_label(self.flavor),
            self.world_ref.as_str(),
            self.locked_pack_identity.as_str(),
            self.component_content_id.as_str(),
            self.lock_identity.as_str(),
            self.parent_tree_id.as_str(),
            self.typed_args_digest.as_str(),
            self.guest_method.as_str(),
        ] {
            hash_field(&mut hasher, field);
        }
        match &self.expected_output_tree_id {
            Some(expected) => {
                hasher.update(&[1]);
                hash_field(&mut hasher, expected);
            }
            None => {
                hasher.update(&[0]);
            }
        }
        Ok(format!("b3:{}", hasher.finalize().to_hex()))
    }
}

fn hash_field(hasher: &mut blake3::Hasher, value: &str) {
    let len = u64::try_from(value.len()).unwrap_or(u64::MAX);
    hasher.update(&len.to_be_bytes());
    hasher.update(value.as_bytes());
}

/// Verifies an import-free locked WASM Operation-Pack commit recipe and proves byte-identical
/// `x86_64-linux` / `aarch64-linux` replay parity.
///
/// Fails closed on:
/// - unlocked or non-`b3:<64 hex>` pack/lock/component/tree identities,
/// - any declared or observed ambient host import,
/// - wrong or missing `x86_64-linux` / `aarch64-linux` architecture labels,
/// - cross-architecture output `tree_id` or receipt divergence,
/// - mismatch against `recipe.expected_output_tree_id`.
pub fn verify_wasm_commit_pack_replay(
    recipe: &WasmCommitPackRecipeV1,
    x86_64: &ArchReplayExecution,
    aarch64: &ArchReplayExecution,
) -> Result<CrossArchParityReceipt, WasmCommitPackError> {
    let recipe_digest = recipe.recipe_digest()?;

    if x86_64.arch != ARCH_X86_64_LINUX {
        return Err(WasmCommitPackError::InvalidArchitecture {
            expected: ARCH_X86_64_LINUX,
            observed: x86_64.arch.clone(),
        });
    }
    if aarch64.arch != ARCH_AARCH64_LINUX {
        return Err(WasmCommitPackError::InvalidArchitecture {
            expected: ARCH_AARCH64_LINUX,
            observed: aarch64.arch.clone(),
        });
    }
    if x86_64.host.trim().is_empty() {
        return Err(WasmCommitPackError::EmptyField("x86_64.host"));
    }
    if aarch64.host.trim().is_empty() {
        return Err(WasmCommitPackError::EmptyField("aarch64.host"));
    }

    if !x86_64.observed_imports.is_empty() {
        return Err(WasmCommitPackError::AmbientHostImportsDetected {
            source: "x86_64.observed_imports",
            imports: x86_64.observed_imports.clone(),
        });
    }
    if !aarch64.observed_imports.is_empty() {
        return Err(WasmCommitPackError::AmbientHostImportsDetected {
            source: "aarch64.observed_imports",
            imports: aarch64.observed_imports.clone(),
        });
    }

    require_locked_b3("x86_64.output_tree_id", &x86_64.output_tree_id)?;
    require_locked_b3("aarch64.output_tree_id", &aarch64.output_tree_id)?;
    require_locked_b3("x86_64.receipt_digest", &x86_64.receipt_digest)?;
    require_locked_b3("aarch64.receipt_digest", &aarch64.receipt_digest)?;

    if x86_64.output_tree_id != aarch64.output_tree_id {
        return Err(WasmCommitPackError::CrossArchOutputDivergence {
            x86_64_tree_id: x86_64.output_tree_id.clone(),
            aarch64_tree_id: aarch64.output_tree_id.clone(),
        });
    }
    if x86_64.receipt_digest != aarch64.receipt_digest {
        return Err(WasmCommitPackError::CrossArchReceiptDivergence {
            x86_64_receipt_digest: x86_64.receipt_digest.clone(),
            aarch64_receipt_digest: aarch64.receipt_digest.clone(),
        });
    }

    if let Some(expected) = &recipe.expected_output_tree_id
        && expected != &x86_64.output_tree_id
    {
        return Err(WasmCommitPackError::ExpectedOutputMismatch {
            expected: expected.clone(),
            observed: x86_64.output_tree_id.clone(),
        });
    }

    let mut parity_hasher = blake3::Hasher::new();
    parity_hasher.update(PARITY_RECEIPT_DOMAIN);
    for field in [
        WASM_PACK_PARITY_RECEIPT_SCHEMA,
        recipe_digest.as_str(),
        recipe.locked_pack_identity.as_str(),
        flavor_label(recipe.flavor),
        x86_64.host.as_str(),
        aarch64.host.as_str(),
        x86_64.output_tree_id.as_str(),
        x86_64.receipt_digest.as_str(),
        aarch64.receipt_digest.as_str(),
    ] {
        hash_field(&mut parity_hasher, field);
    }

    Ok(CrossArchParityReceipt {
        schema: WASM_PACK_PARITY_RECEIPT_SCHEMA.to_string(),
        recipe_digest,
        locked_pack_identity: recipe.locked_pack_identity.clone(),
        flavor: recipe.flavor,
        x86_64_host: x86_64.host.clone(),
        aarch64_host: aarch64.host.clone(),
        output_tree_id: x86_64.output_tree_id.clone(),
        x86_64_receipt_digest: x86_64.receipt_digest.clone(),
        aarch64_receipt_digest: aarch64.receipt_digest.clone(),
        parity_digest: format!("b3:{}", parity_hasher.finalize().to_hex()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b3(label: &str) -> String {
        format!("b3:{}", blake3::hash(label.as_bytes()).to_hex())
    }

    fn valid_recipe(flavor: WasmPackFlavor) -> WasmCommitPackRecipeV1 {
        WasmCommitPackRecipeV1 {
            schema: WASM_PACK_RECIPE_SCHEMA.to_string(),
            pack_id: "onix-egglog-rewrite".to_string(),
            flavor,
            world_ref: OPERATION_PACK_WORLD_REF.to_string(),
            locked_pack_identity: b3("pack-id"),
            component_content_id: b3("wasm-component-bytes"),
            lock_identity: b3("pack-lock"),
            parent_tree_id: b3("parent-tree"),
            typed_args_digest: b3("typed-args"),
            guest_method: "apply_rewrite".to_string(),
            declared_imports: Vec::new(),
            observed_imports: Vec::new(),
            expected_output_tree_id: Some(b3("output-tree")),
        }
    }

    fn valid_exec(arch: &str, host: &str, tree_label: &str, receipt_label: &str) -> ArchReplayExecution {
        ArchReplayExecution {
            arch: arch.to_string(),
            host: host.to_string(),
            output_tree_id: b3(tree_label),
            receipt_digest: b3(receipt_label),
            observed_imports: Vec::new(),
        }
    }

    #[test]
    fn verifies_locked_import_free_cross_arch_parity_for_all_flavors() {
        for flavor in [
            WasmPackFlavor::EgglogRewrite,
            WasmPackFlavor::PijulResidual,
            WasmPackFlavor::CairnCheck,
            WasmPackFlavor::CustomLocked,
        ] {
            let recipe = valid_recipe(flavor);
            let x86 = valid_exec(ARCH_X86_64_LINUX, "aspen3", "output-tree", "receipt-v1");
            let arm = valid_exec(ARCH_AARCH64_LINUX, "britton-mac-pro", "output-tree", "receipt-v1");

            let receipt = verify_wasm_commit_pack_replay(&recipe, &x86, &arm).expect("parity verified");
            assert_eq!(receipt.schema, WASM_PACK_PARITY_RECEIPT_SCHEMA);
            assert_eq!(receipt.flavor, flavor);
            assert_eq!(receipt.output_tree_id, b3("output-tree"));
            assert_eq!(receipt.x86_64_host, "aspen3");
            assert_eq!(receipt.aarch64_host, "britton-mac-pro");
            assert!(is_locked_b3_identity(&receipt.parity_digest));
        }
    }

    #[test]
    fn rejects_ambient_host_imports_fail_closed() {
        let mut recipe = valid_recipe(WasmPackFlavor::PijulResidual);
        recipe.declared_imports = vec!["wasi:filesystem/preopens@0.2.0".to_string()];
        let x86 = valid_exec(ARCH_X86_64_LINUX, "aspen3", "output-tree", "receipt-v1");
        let arm = valid_exec(ARCH_AARCH64_LINUX, "britton-mac-pro", "output-tree", "receipt-v1");

        let err = verify_wasm_commit_pack_replay(&recipe, &x86, &arm).expect_err("must reject declared import");
        assert!(matches!(
            err,
            WasmCommitPackError::AmbientHostImportsDetected {
                source: "recipe.declared_imports",
                ..
            }
        ));

        let clean_recipe = valid_recipe(WasmPackFlavor::CairnCheck);
        let mut tainted_arm = valid_exec(ARCH_AARCH64_LINUX, "britton-mac-pro", "output-tree", "receipt-v1");
        tainted_arm.observed_imports = vec!["wasi:clocks/wall-clock@0.2.0".to_string()];
        let err = verify_wasm_commit_pack_replay(&clean_recipe, &x86, &tainted_arm)
            .expect_err("must reject runtime observed import");
        assert!(matches!(
            err,
            WasmCommitPackError::AmbientHostImportsDetected {
                source: "aarch64.observed_imports",
                ..
            }
        ));
    }

    #[test]
    fn rejects_unlocked_pack_references_fail_closed() {
        let mut recipe = valid_recipe(WasmPackFlavor::EgglogRewrite);
        recipe.locked_pack_identity = "onix-egglog:latest".to_string();
        let x86 = valid_exec(ARCH_X86_64_LINUX, "aspen3", "output-tree", "receipt-v1");
        let arm = valid_exec(ARCH_AARCH64_LINUX, "britton-mac-pro", "output-tree", "receipt-v1");

        let err = verify_wasm_commit_pack_replay(&recipe, &x86, &arm).expect_err("must reject unlocked pack ref");
        assert!(matches!(
            err,
            WasmCommitPackError::UnlockedPackReference {
                field: "locked_pack_identity",
                ..
            }
        ));

        // Uppercase or truncated hex is also rejected fail-closed
        let mut upper_recipe = valid_recipe(WasmPackFlavor::CustomLocked);
        upper_recipe.lock_identity = upper_recipe.lock_identity.to_uppercase();
        let err = upper_recipe.validate().expect_err("must reject uppercase hex");
        assert!(matches!(
            err,
            WasmCommitPackError::UnlockedPackReference {
                field: "lock_identity",
                ..
            }
        ));
    }

    #[test]
    fn rejects_cross_arch_output_divergence_fail_closed() {
        let recipe = valid_recipe(WasmPackFlavor::EgglogRewrite);
        let x86 = valid_exec(ARCH_X86_64_LINUX, "aspen3", "output-tree", "receipt-v1");
        let arm = valid_exec(ARCH_AARCH64_LINUX, "britton-mac-pro", "output-tree-diverged", "receipt-v1");

        let err = verify_wasm_commit_pack_replay(&recipe, &x86, &arm).expect_err("must reject arch divergence");
        assert!(matches!(err, WasmCommitPackError::CrossArchOutputDivergence { .. }));
    }
}
