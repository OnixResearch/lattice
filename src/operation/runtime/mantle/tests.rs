use super::*;

const SAMPLE_PUBKEY_HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn sample_target() -> MantleTarget {
    MantleTarget {
        repository_root: AdmittedRoot::parse("/tmp/mantle-repo").expect("admitted repo root"),
        store_dir: None,
        state_dir: None,
    }
}

fn json_args(pairs: &[(&str, serde_json::Value)]) -> std::collections::BTreeMap<String, serde_json::Value> {
    pairs.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

#[test]
fn classifies_read_only_vs_mutation_methods_exhaustively() {
    for method in MantleMethod::ALL {
        let parsed = MantleMethod::parse(method.as_str()).expect("round-trip parse");
        assert_eq!(parsed, method);
        assert_eq!(method.required_capabilities(), &[crate::operation::model::CapabilityClass::ProcessRead]);
        match method {
            MantleMethod::Build => {
                assert!(method.is_mutating());
                assert_eq!(method.side_effect(), crate::operation::model::SideEffectClass::Mutation);
            }
            MantleMethod::Doctor
            | MantleMethod::Eval
            | MantleMethod::Sbom
            | MantleMethod::Search
            | MantleMethod::Verify => {
                assert!(!method.is_mutating());
                assert_eq!(method.side_effect(), crate::operation::model::SideEffectClass::ReadOnly);
            }
        }
    }
    assert_eq!(MantleMethod::parse("mutate"), Err(MantleError::UnsupportedMethod));
}

#[test]
fn builds_verified_argv_for_all_six_methods() {
    let target = sample_target();
    let eval_argv = build_mantle_arguments(
        MantleMethod::Eval,
        &json_args(&[
            ("path", serde_json::json!("mantle.ncl")),
            ("field", serde_json::json!("packages.default")),
        ]),
        &target,
    )
    .expect("eval argv");
    assert_eq!(eval_argv, vec![
        "eval",
        "/tmp/mantle-repo/mantle.ncl",
        "--json",
        "--allow-root",
        "/tmp/mantle-repo",
        "--no-cache",
        "--field",
        "packages.default",
    ]);

    let search_argv = build_mantle_arguments(
        MantleMethod::Search,
        &json_args(&[
            ("query", serde_json::json!("ripgrep")),
            ("limit", serde_json::json!(10)),
        ]),
        &target,
    )
    .expect("search argv");
    assert_eq!(search_argv, vec!["search", "--json", "--limit", "10", "--", "ripgrep"]);

    let doctor_argv = build_mantle_arguments(MantleMethod::Doctor, &json_args(&[]), &target).expect("doctor argv");
    assert_eq!(doctor_argv, vec!["doctor", "--json"]);

    let sbom_argv = build_mantle_arguments(
        MantleMethod::Sbom,
        &json_args(&[
            ("lockfile", serde_json::json!("Cargo.lock")),
            ("format", serde_json::json!("spdx")),
        ]),
        &target,
    )
    .expect("sbom argv");
    assert_eq!(sbom_argv, vec![
        "sbom",
        "--lock",
        "/tmp/mantle-repo/Cargo.lock",
        "--format",
        "spdx",
        "--name",
        "workspace",
        "--json",
    ]);

    let sbom_named_argv = build_mantle_arguments(
        MantleMethod::Sbom,
        &json_args(&[
            ("lockfile", serde_json::json!("crates/foo/Cargo.lock")),
            ("name", serde_json::json!("custom-proj")),
        ]),
        &target,
    )
    .expect("named sbom argv");
    assert_eq!(sbom_named_argv, vec![
        "sbom",
        "--lock",
        "/tmp/mantle-repo/crates/foo/Cargo.lock",
        "--format",
        "cyclonedx",
        "--name",
        "custom-proj",
        "--json",
    ]);

    let store_verify = build_mantle_arguments(
        MantleMethod::Verify,
        &json_args(&[
            ("target_kind", serde_json::json!("store")),
            ("target_path", serde_json::json!("/mantle/store/abc-pkg")),
        ]),
        &target,
    )
    .expect("store verify argv");
    assert_eq!(store_verify, vec!["store", "verify", "--json", "abc-pkg"]);

    let bin_verify = build_mantle_arguments(
        MantleMethod::Verify,
        &json_args(&[
            ("target_kind", serde_json::json!("binary")),
            ("target_path", serde_json::json!("target/release/app")),
            ("trusted_pubkeys", serde_json::json!([SAMPLE_PUBKEY_HEX])),
        ]),
        &target,
    )
    .expect("binary verify argv");
    assert_eq!(bin_verify, vec![
        "verify",
        "--json",
        "--trusted-pubkey",
        SAMPLE_PUBKEY_HEX,
        "/tmp/mantle-repo/target/release/app",
    ]);

    let build_file =
        build_mantle_arguments(MantleMethod::Build, &json_args(&[("target", serde_json::json!("pkg.ncl"))]), &target)
            .expect("build file argv");
    assert_eq!(build_file, vec![
        "build",
        "/tmp/mantle-repo/pkg.ncl",
        "--json",
        "--store",
        "/tmp/mantle-repo/.mantle/store",
        "--state-dir",
        "/tmp/mantle-repo/.mantle/state",
    ]);

    let build_sel =
        build_mantle_arguments(MantleMethod::Build, &json_args(&[("target", serde_json::json!(".#default"))]), &target)
            .expect("build selector argv");
    assert_eq!(build_sel, vec![
        "build",
        ".#default",
        "--json",
        "--store",
        "/tmp/mantle-repo/.mantle/store",
        "--state-dir",
        "/tmp/mantle-repo/.mantle/state",
    ]);
}

#[test]
fn rejects_path_traversal_flag_injection_unknown_args_and_invalid_inputs() {
    let target = sample_target();
    assert_eq!(
        build_mantle_arguments(
            MantleMethod::Eval,
            &json_args(&[("path", serde_json::json!("../secret.ncl"))]),
            &target
        ),
        Err(MantleError::PathTraversal)
    );
    assert_eq!(
        build_mantle_arguments(MantleMethod::Eval, &json_args(&[("path", serde_json::json!("-o.ncl"))]), &target),
        Err(MantleError::FlagInjection)
    );
    assert_eq!(
        build_mantle_arguments(MantleMethod::Eval, &json_args(&[("path", serde_json::json!("a\0b.ncl"))]), &target),
        Err(MantleError::NullByteRejected)
    );
    assert_eq!(
        build_mantle_arguments(
            MantleMethod::Eval,
            &json_args(&[
                ("path", serde_json::json!("a.ncl")),
                ("extra_unknown", serde_json::json!(true)),
            ]),
            &target
        ),
        Err(MantleError::UnknownArgument)
    );
    assert_eq!(
        build_mantle_arguments(MantleMethod::Search, &json_args(&[("query", serde_json::json!("--help"))]), &target),
        Err(MantleError::FlagInjection)
    );
    assert_eq!(
        build_mantle_arguments(MantleMethod::Search, &json_args(&[("query", serde_json::json!("   "))]), &target),
        Err(MantleError::EmptyValue("query"))
    );
    assert_eq!(
        build_mantle_arguments(
            MantleMethod::Search,
            &json_args(&[("query", serde_json::json!("rg")), ("limit", serde_json::json!(999))]),
            &target,
        ),
        Err(MantleError::InvalidSearchLimit)
    );
    assert_eq!(
        build_mantle_arguments(
            MantleMethod::Sbom,
            &json_args(&[
                ("lockfile", serde_json::json!("Cargo.lock")),
                ("format", serde_json::json!("yaml"))
            ]),
            &target,
        ),
        Err(MantleError::InvalidSbomFormat)
    );
    assert_eq!(
        build_mantle_arguments(
            MantleMethod::Verify,
            &json_args(&[
                ("target_kind", serde_json::json!("directory")),
                ("target_path", serde_json::json!("bin/app")),
            ]),
            &target,
        ),
        Err(MantleError::InvalidVerifyTargetKind)
    );
    assert_eq!(
        build_mantle_arguments(
            MantleMethod::Verify,
            &json_args(&[
                ("target_kind", serde_json::json!("store")),
                ("target_path", serde_json::json!("/etc/passwd")),
            ]),
            &target,
        ),
        Err(MantleError::StorePathOutsideAdmittedRoots)
    );
    assert_eq!(
        build_mantle_arguments(
            MantleMethod::Verify,
            &json_args(&[
                ("target_kind", serde_json::json!("store")),
                ("target_path", serde_json::json!("/mantle/store-evil/pkg")),
            ]),
            &target,
        ),
        Err(MantleError::StorePathOutsideAdmittedRoots)
    );
    // LOW-4: target_kind = "store" must NEVER admit workspace files inside repository_root.
    assert_eq!(
        build_mantle_arguments(
            MantleMethod::Verify,
            &json_args(&[
                ("target_kind", serde_json::json!("store")),
                ("target_path", serde_json::json!("/tmp/mantle-repo/Cargo.toml")),
            ]),
            &target,
        ),
        Err(MantleError::StorePathOutsideAdmittedRoots)
    );
    assert_eq!(
        build_mantle_arguments(
            MantleMethod::Verify,
            &json_args(&[
                ("target_kind", serde_json::json!("store")),
                ("target_path", serde_json::json!("sub/file")),
            ]),
            &target,
        ),
        Err(MantleError::StorePathOutsideAdmittedRoots)
    );
    // Invalid pubkey format rejected fail-closed.
    assert_eq!(
        build_mantle_arguments(
            MantleMethod::Verify,
            &json_args(&[
                ("target_kind", serde_json::json!("binary")),
                ("target_path", serde_json::json!("bin/app")),
                ("trusted_pubkeys", serde_json::json!(["not-a-64-hex-key"])),
            ]),
            &target,
        ),
        Err(MantleError::InvalidTrustedPubkey)
    );
    assert_eq!(
        build_mantle_arguments(MantleMethod::Build, &json_args(&[("target", serde_json::json!("--impure"))]), &target),
        Err(MantleError::FlagInjection)
    );
}

#[test]
fn places_store_flags_before_double_dash_for_search() {
    let target = MantleTarget {
        repository_root: AdmittedRoot::parse("/tmp/mantle-repo").expect("repo root"),
        store_dir: Some(AdmittedRoot::parse("/tmp/mantle-store").expect("store dir")),
        state_dir: Some(AdmittedRoot::parse("/tmp/mantle-state").expect("state dir")),
    };
    let argv = build_mantle_arguments(
        MantleMethod::Search,
        &json_args(&[("query", serde_json::json!("rg")), ("limit", serde_json::json!(5))]),
        &target,
    )
    .expect("search argv with store flags");
    assert_eq!(argv, vec![
        "search",
        "--json",
        "--limit",
        "5",
        "--store",
        "/tmp/mantle-store",
        "--state-dir",
        "/tmp/mantle-state",
        "--",
        "rg",
    ]);
}

#[test]
fn executable_resolver_honors_env_override_and_fails_closed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let exe_path = dir.path().join("fake-mantle");
    std::fs::write(&exe_path, "#!/bin/sh\necho ok\n").expect("write fake exe");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&exe_path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let non_exe = dir.path().join("not-executable");
    std::fs::write(&non_exe, "plain text").expect("write non-exe");

    let resolved = resolve_executable_with_sources(Some(exe_path.as_os_str()), None, || None).expect("env override");
    assert_eq!(resolved, std::fs::canonicalize(&exe_path).expect("canonical"));

    let bad_env =
        resolve_executable_with_sources(Some(non_exe.as_os_str()), Some(&exe_path), || Some(exe_path.clone()));
    assert_eq!(bad_env, Err(MantleError::ExecutableNotValid));

    let configured = resolve_executable_with_sources(None, Some(&exe_path), || None).expect("configured exe");
    assert_eq!(configured, std::fs::canonicalize(&exe_path).expect("canonical"));

    let missing = resolve_executable_with_sources(None, None, || None);
    assert_eq!(missing, Err(MantleError::ExecutableNotFound));
}

#[test]
fn admit_portable_spec_is_pure_and_zero_io_for_nonexistent_paths() {
    let spec = PortableMantleOperation {
        method: "eval".to_string(),
        repository_root: "/nonexistent/ci/workspace/path".to_string(),
        arguments: json_args(&[("path", serde_json::json!("mantle.ncl"))]),
        store_dir: None,
        state_dir: None,
        allow_mutation: false,
    };
    let plan_a = admit_portable_spec(&spec).expect("pure zero-IO admission must succeed");
    let plan_b = admit_portable_spec(&spec).expect("deterministic repeated admission");
    assert_eq!(plan_a, plan_b);
    assert!(is_logical_runtime_plan(&plan_a));
    assert_eq!(plan_a.runtime.executable_path, MANTLE_LOGICAL_EXECUTABLE_PATH);
    assert_eq!(plan_a.runtime.executor_identity, logical_executor_identity());
}
