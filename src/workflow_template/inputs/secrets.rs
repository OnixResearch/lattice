//! The secret-like input rule. Pure.
//!
//! Parameter types already exclude free text, but a `relative_path` value is caller text over
//! letters, digits, `.`, `_`, `-` and `/`, so it can still carry a token. Run inputs are never a
//! secret channel; credential references are. The rule applies only to `relative_path`
//! parameters. A `bool` or bounded `integer` cannot carry a credential, and an `enum` value is
//! one of the reviewed manifest tokens, like a default. It refuses:
//!
//! - a `relative_path` parameter whose name, or whose binding key after `LATTICE_PARAM_`, has a
//!   secret word as an `_`-separated word (see [`SECRET_WORDS`]) or a qualifier followed by `key`
//!   (see [`KEY_QUALIFIERS`]), ignoring ASCII case;
//! - a supplied `relative_path` value with a `/`-separated component, or its stem before the first
//!   `.`, that is a known provider token: its prefix followed by at least that format's minimum
//!   suffix drawn only from that format's alphabet (see [`secret_screen_core::TOKEN_FORMATS`]);
//! - a supplied `relative_path` value with a `.`-separated piece that, without its `-` and `_`, has
//!   at least [`TOKEN_RUN_MIN_BYTES`] letters and digits, mixes uppercase, lowercase and digits,
//!   and has lowercase runs averaging under [`WORD_RUN_MEAN_BYTES`] bytes.
//!
//! A binding into a credential-bound key cannot occur: every target key starts with
//! `LATTICE_PARAM_`, and #27's `validate_targets` refuses any node credential key with that
//! prefix at load.

pub use secret_screen_core::is_secret_identifier;
pub use secret_screen_core::is_secret_value;

// r[impl lattice.workflow_templates.run_inputs.secrets]
/// Refuse secret-like `relative_path` parameter names, binding keys, and supplied values. The
/// diagnostic names only the declared parameter.
pub fn screen(
    declared: &[super::super::params::ParamDeclaration],
    supplied: &std::collections::BTreeMap<String, super::super::params::ParamValue>,
) -> Result<(), super::InputError> {
    let caller_text = declared
        .iter()
        .filter(|declaration| matches!(declaration.value_type, super::super::params::ParamType::RelativePath { .. }));
    for declaration in caller_text {
        // #27's `validate_targets` refuses a credential key with this prefix, so no target can
        // receive a credential.
        debug_assert!(
            declaration
                .bindings
                .iter()
                .all(|target| target.shell_env.starts_with(super::super::params::PARAM_ENV_PREFIX))
        );
        let refuse = |reason| super::InputError::SecretLike {
            param: declaration.name.clone(),
            reason,
        };
        let mut keys = declaration.bindings.iter().map(|target| {
            target.shell_env.strip_prefix(super::super::params::PARAM_ENV_PREFIX).unwrap_or(&target.shell_env)
        });
        if is_secret_identifier(&declaration.name) || keys.any(is_secret_identifier) {
            return Err(refuse(super::SecretReason::Name));
        }
        if let Some(super::super::params::ParamValue::Text(value)) = supplied.get(&declaration.name)
            && is_secret_value(value)
        {
            return Err(refuse(super::SecretReason::Value));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
