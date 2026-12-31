use std::process::ExitCode;

mod cli;
#[path = "doctor/core.rs"]
mod doctor;

fn install_post_quantum_tls_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none()
        && let Err(_already_installed) = rustls::crypto::aws_lc_rs::default_provider().install_default()
    {
        // Another thread initialized the process-wide TLS crypto provider concurrently.
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    install_post_quantum_tls_provider();
    match cli::run_main().await {
        Ok(exit_code) => exit_code,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::cli::args::Args;
    use crate::cli::args::CliCommand;
    use crate::cli::headless::CliCasExecutionOptions;
    use crate::cli::headless::parse_root_bindings;

    #[cfg(unix)]
    #[test]
    fn log_file_is_private() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().expect("temporary log directory");
        let log_path = directory.path().join(crate::cli::LOG_FILE_NAME);
        crate::cli::open_log_file(&log_path).expect("log file opens");
        let mode = std::fs::metadata(&log_path).expect("log file exists").permissions().mode();
        assert_eq!(mode & 0o777, crate::cli::PRIVATE_LOG_FILE_MODE);
    }

    #[cfg(unix)]
    #[test]
    fn log_file_open_rejects_symlink() {
        let directory = tempfile::tempdir().expect("temporary log directory");
        let victim = directory.path().join("victim");
        std::fs::write(&victim, b"keep").expect("victim file writes");
        let log_path = directory.path().join(crate::cli::LOG_FILE_NAME);
        std::os::unix::fs::symlink(&victim, &log_path).expect("log symlink creates");

        assert!(crate::cli::open_log_file(&log_path).is_err());
        assert_eq!(std::fs::read(victim).expect("victim file reads"), b"keep");
    }

    #[test]
    fn parse_root_bindings_accepts_valid_and_rejects_malformed_or_traversal() {
        let ok = parse_root_bindings(&[
            "audit=/tmp/kiln-ui-full-audit".to_string(),
            "artifacts=/var/tmp/lattice-artifacts".to_string(),
        ])
        .expect("valid root bindings parse");
        assert_eq!(ok.get("audit"), Some(&std::path::PathBuf::from("/tmp/kiln-ui-full-audit")));
        assert_eq!(ok.get("artifacts"), Some(&std::path::PathBuf::from("/var/tmp/lattice-artifacts")));

        assert!(parse_root_bindings(&["missing-eq".to_string()]).is_err());
        assert!(parse_root_bindings(&["=empty-name".to_string()]).is_err());
        assert!(parse_root_bindings(&["bad/name=/tmp".to_string()]).is_err());
        assert!(parse_root_bindings(&["rel=relative/path".to_string()]).is_err());
        assert!(parse_root_bindings(&["esc=/tmp/../etc".to_string()]).is_err());
        assert!(parse_root_bindings(&["dup=/tmp/a".to_string(), "dup=/tmp/b".to_string()]).is_err());
    }

    #[test]
    fn cli_cas_and_aspen_iroh_options_parse_and_fail_closed() {
        use clap::Parser;

        let dir = tempfile::tempdir().expect("tempdir");
        let valid_spec_path = dir.path().join("aspen-valid.json");
        let valid_spec = lattice::execution_binding::AspenIrohExecutorSpec {
            target_host: "aspen3".to_owned(),
            iroh_peer: Some("a".repeat(64)),
            compute_view: "rust-build".to_owned(),
            ram_mib: 4096,
            ttl_secs: 300,
            workspace_cas_root: dir.path().display().to_string(),
            fallback_local: false,
        };
        std::fs::write(&valid_spec_path, serde_json::to_vec(&valid_spec).expect("serialize spec")).expect("write spec");

        let parsed = Args::try_parse_from([
            "lattice",
            "run",
            "demo",
            "--cas-dir",
            &dir.path().display().to_string(),
            "--aspen-iroh-spec",
            &valid_spec_path.display().to_string(),
        ])
        .expect("valid cli args parse");
        let Some(CliCommand::Run(run_args)) = parsed.command else {
            panic!("expected Run subcommand");
        };
        let options = CliCasExecutionOptions::from_run_args(&run_args).expect("valid options");
        assert_eq!(options.cas_dir, Some(dir.path().to_path_buf()));
        assert_eq!(options.aspen_iroh_spec, Some(valid_spec));
        let _executor = options.apply_to_executor(lattice::engine::Executor::new()).expect("wire onto executor");

        // Invalid spec fails closed.
        let invalid_spec_path = dir.path().join("aspen-invalid.json");
        let invalid_spec = lattice::execution_binding::AspenIrohExecutorSpec {
            target_host: "aspen3; rm -rf /".to_owned(),
            iroh_peer: None,
            compute_view: "rust-build".to_owned(),
            ram_mib: 4096,
            ttl_secs: 300,
            workspace_cas_root: "/var/lib/kiln2/cas".to_owned(),
            fallback_local: false,
        };
        std::fs::write(&invalid_spec_path, serde_json::to_vec(&invalid_spec).expect("serialize"))
            .expect("write invalid spec");
        let parsed_invalid = Args::try_parse_from([
            "lattice",
            "run",
            "demo",
            "--aspen-iroh-spec",
            &invalid_spec_path.display().to_string(),
        ])
        .expect("cli args parse");
        let Some(CliCommand::Run(invalid_run_args)) = parsed_invalid.command else {
            panic!("expected Run subcommand");
        };
        assert!(CliCasExecutionOptions::from_run_args(&invalid_run_args).is_err());

        // Path-traversal CAS dir fails closed when applied to executor.
        let parsed_bad_cas =
            Args::try_parse_from(["lattice", "run", "demo", "--cas-dir", "/tmp/../etc"]).expect("parse");
        let Some(CliCommand::Run(bad_cas_args)) = parsed_bad_cas.command else {
            panic!("expected Run subcommand");
        };
        let bad_cas_opts = CliCasExecutionOptions::from_run_args(&bad_cas_args).expect("parse opts");
        assert!(bad_cas_opts.apply_to_executor(lattice::engine::Executor::new()).is_err());
    }

    #[test]
    fn post_quantum_tls_provider_prefers_x25519_mlkem768_and_installs_default() {
        let provider = rustls::crypto::aws_lc_rs::default_provider();
        let first_kx = provider.kx_groups.first().expect("aws-lc-rs provider exposes kx groups");
        assert_eq!(first_kx.name(), rustls::NamedGroup::X25519MLKEM768);

        super::install_post_quantum_tls_provider();
        let installed = rustls::crypto::CryptoProvider::get_default().expect("default provider installed");
        let installed_first_kx = installed.kx_groups.first().expect("installed provider exposes kx groups");
        assert_eq!(installed_first_kx.name(), rustls::NamedGroup::X25519MLKEM768);
    }
}
