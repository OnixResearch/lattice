//! Runs bound to typed inputs: effects, records, `runs show`, `authority inspect`, and inputless
//! stability.

mod common;
#[path = "support/run_inputs.rs"]
mod fixture;

use fixture::Fixture;
use fixture::args;

const DISTINCT_VALUE: &str = "probe/zzdistinctzz";

fn admit_ok(
    fixture: &Fixture,
    store: &lattice::store::Store,
    cli: &[&str],
) -> lattice::workflow_template::inputs::Admitted {
    fixture.admit_inputs(store, fixture::BUNDLE, &args(cli), None).expect("inputs admit")
}

/// An identity without its report's prefix, `b3:` in `runs show` and `blake3:` in `authority`.
fn hex(identity: &serde_json::Value) -> &str {
    let text = identity.as_str().expect("identity is text");
    text.split_once(':').map_or(text, |(_, hex)| hex)
}

fn stdout_of(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// A `runs show` report with its wall-clock fields removed.
fn timeless(report: &str) -> serde_json::Value {
    let mut value: serde_json::Value = serde_json::from_str(report).expect("report parses");
    value["lifecycle"]["started_epoch_ms"] = serde_json::Value::Null;
    value["lifecycle"]["finished_epoch_ms"] = serde_json::Value::Null;
    value
}

// r[verify lattice.workflow_templates.run_inputs.record]
// r[verify lattice.workflow_templates.run_inputs.inspection]
// r[verify lattice.workflow_templates.run_inputs.record.scenario.recorded]
// r[verify lattice.workflow_templates.run_inputs.inspection.scenario.omitted]
#[tokio::test]
async fn a_bound_run_records_its_input_identity_and_shows_it_without_values() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let admitted = admit_ok(&fixture, &store, &["format=json", "count=3", &format!("target={DISTINCT_VALUE}")]);
    let provider = common::authority::TestRunContextProvider::new();
    let identity = admitted.identity().clone();
    let summary = admitted.run_with_authority_provider(&store, &provider).await.expect("bound run completes");
    assert_eq!(summary.status, lattice::headless::HeadlessRunStatus::Succeeded);
    assert!(fixture.marker.exists(), "the admitted run reached its node effects");
    let details = store.load_run_details(summary.run_id).unwrap().expect("details recorded");
    let printed = details
        .nodes
        .iter()
        .flat_map(|node| &node.outputs)
        .any(|output| output.text.trim() == format!("false 3 json {DISTINCT_VALUE}"));
    assert!(printed, "the probe received each value as one argument");
    let recorded = store.load_run_inputs(summary.run_id).unwrap().expect("inputs recorded");
    assert_eq!(recorded.run_id, summary.run_id);
    assert_eq!(recorded.inputs, identity);
    drop(store);

    let report = lattice::run::shell::inspect_path(&fixture.store_path(), summary.run_id).expect("run inspects");
    assert!(report.valid, "diagnostics: {:?}", report.diagnostic_codes);
    let json = lattice::run::inspection::render_json(&report).expect("renders");
    let text = lattice::run::inspection::render_text(&report);
    for rendered in [&json, &text] {
        assert!(!rendered.contains("zzdistinctzz") && !rendered.contains(fixture::BUNDLE), "content is omitted");
    }
    assert!(text.contains(&format!("inputs template=b3:{} ", identity.template.as_str())), "{text}");
    assert!(text.contains("content=omitted\ninput count kind=integer supplied=true\n"), "{text}");
    assert!(text.contains("input enabled kind=bool supplied=false\n"), "{text}");
    let inputs = report.inputs.expect("inputs shown");
    assert_eq!(inputs.values, format!("b3:{}", identity.values.as_str()));
    assert_eq!(inputs.workflow_revision, format!("b3:{}", identity.workflow.content_hash.as_str()));
    let shown = inputs.params.iter().map(|param| (param.name.as_str(), param.supplied)).collect::<Vec<_>>();
    assert_eq!(shown, [("count", true), ("enabled", false), ("format", true), ("target", true)]);

    let mut foreign = recorded.clone();
    foreign.run_id = lattice::engine::RunId(summary.run_id.0 + 1);
    let record = lattice::store::RunRecord {
        run_id: summary.run_id,
        owner: lattice::store::RunOwner::Unscoped,
        workflow_name: fixture::BUNDLE.into(),
        started_epoch_ms: 1,
        finished_epoch_ms: Some(2),
        node_count: 2,
        cache_hits: 0,
        failures: 0,
    };
    let input = lattice::run::inspection::Input {
        record: &record,
        details: None,
        replay_events: None,
        orchestration: None,
    };
    let mismatched = lattice::run::inspection::inspect_with_inputs(input, Some(&foreign));
    assert!(!mismatched.valid && mismatched.inputs.is_none());
    assert_eq!(mismatched.diagnostic_codes, [lattice::run::inspection::DiagnosticCode::InputsIdentityMismatch]);
}

// r[verify lattice.workflow_templates.run_inputs.scenario.refused]
#[test]
fn refused_inputs_stop_before_any_effect_run_id_or_record() {
    let fixture = Fixture::new();
    for inputs in [
        &["count=9"][..],
        &["format=json", "count=9"],
        &["format=json", "target=../zzsecretzz"],
        &["format=json", "nope=1"],
    ] {
        let mut cli = vec!["run", fixture::BUNDLE];
        for input in inputs {
            cli.extend(["--input", input]);
        }
        let output = fixture.cli(&cli);
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("zzsecretzz"), "values are never echoed");
    }
    assert!(!fixture.marker.exists(), "no node ran");
    let store = fixture.store();
    assert!(store.list_runs(16).unwrap().is_empty(), "no run record");
    assert!(store.load_run_inputs(lattice::engine::RunId(0)).unwrap().is_none(), "no input record");
    assert_eq!(store.next_run_id().unwrap(), lattice::engine::RunId(0), "no run id was reserved");
}

// r[verify lattice.workflow_templates.run_inputs.authority]
// r[verify lattice.workflow_templates.run_inputs.authority.scenario.bound]
#[test]
fn authority_inspect_with_inputs_reports_the_bound_revision_that_runs() {
    let fixture = Fixture::new();
    let inspect = |extra: &[&str]| {
        let mut cli = vec!["authority", "inspect", fixture::BUNDLE];
        cli.extend(extra);
        let output = fixture.cli(&cli);
        assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
        stdout_of(&output)
    };
    let file = fixture.input_file("inputs.json", r#"{"count": 2}"#);
    let file = file.to_str().expect("utf-8 path");
    let target = format!("target={DISTINCT_VALUE}");
    let bound_text = inspect(&["--input", "format=json", "--input", &target, "--input-file", file]);
    assert!(!bound_text.contains("zzdistinctzz"));
    let bound: serde_json::Value = serde_json::from_str(&bound_text).unwrap();
    let saved: serde_json::Value = serde_json::from_str(&inspect(&[])).unwrap();
    assert_ne!(bound["workflow_revision"], saved["workflow_revision"]);
    assert_eq!(bound["grants"], saved["grants"], "inputs never change grants");
    assert_eq!(
        bound["inputs"]["workflow_revision"], bound["workflow_revision"],
        "one hash renders one way in one report"
    );
    assert!(bound["workflow_revision"].as_str().is_some_and(|revision| revision.starts_with("blake3:")));

    let profile = lattice::engine::effect::standalone::core::Profile {
        schema: bound["schema"].as_str().unwrap().into(),
        workflow_revision: bound["workflow_revision"].as_str().unwrap().into(),
        machine_identity: bound["machine_identity"].as_str().unwrap().into(),
        policy_ref: bound["policy_ref"].as_str().unwrap().into(),
        expires_at_unix_ms: 4_102_444_800_000,
        grants: serde_json::from_value(bound["grants"].clone()).unwrap(),
        roots: Default::default(),
    };
    std::fs::write(fixture.dir.path().join("authority.json"), serde_json::to_vec(&profile).unwrap()).unwrap();
    let authority = fixture.dir.path().join("authority.ncl");
    std::fs::write(&authority, "import \"authority.json\"\n").unwrap();
    fixture.write_config(Some(&authority));

    let other = fixture.cli(&[
        "run",
        fixture::BUNDLE,
        "--input",
        "format=text",
        "--input",
        &target,
        "--input-file",
        file,
    ]);
    assert!(!other.status.success(), "other values have another revision the profile does not grant");
    assert!(!fixture.marker.exists());
    let run = fixture.cli(&[
        "run",
        fixture::BUNDLE,
        "--input",
        "format=json",
        "--input",
        &target,
        "--input-file",
        file,
        "--output",
        "json",
    ]);
    assert!(run.status.success(), "stderr: {}", String::from_utf8_lossy(&run.stderr));
    assert!(fixture.marker.exists(), "the inspected values run under the inspected grants");
    let summary: serde_json::Value = serde_json::from_slice(&run.stdout).unwrap();
    let shown = fixture.cli(&["runs", "show", &summary["run_id"].to_string(), "--output", "json"]);
    let shown: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    for key in ["template", "bound", "workflow_revision", "values"] {
        assert_eq!(hex(&shown["inputs"][key]), hex(&bound["inputs"][key]), "the run records the inspected {key}");
        assert!(shown["inputs"][key].as_str().is_some_and(|value| value.starts_with("b3:")));
    }
    assert_eq!(shown["inputs"]["params"], bound["inputs"]["params"]);
}

// r[verify lattice.workflow_templates.run_inputs.scenario.inputless]
#[test]
fn inputless_runs_keep_identity_records_and_output_bytes() {
    let fixture = Fixture::new();
    let saved = fixture.store().load_workflow(fixture::BUNDLE).unwrap().unwrap();
    let plain = tempfile::tempdir().unwrap();
    let plain_state = plain.path().join("state");
    std::fs::create_dir_all(&plain_state).unwrap();
    let plain_config = plain.path().join("config.ncl");
    let state = serde_json::to_string(&plain_state).unwrap();
    std::fs::write(&plain_config, format!("{{ data_dir = {state}, default_timeout_secs = 5, shell = \"sh\", }}\n"))
        .unwrap();
    let store = lattice::store::Store::new(plain_state.join("lattice.redb")).unwrap();
    let mut hand_copy = saved.clone();
    hand_copy.catalog_revision = None;
    store.save_workflow(&hand_copy).expect("hand save without a template");
    drop(store);

    let expected =
        serde_json::to_string_pretty(&lattice::engine::effect::standalone::inspect_workflow(&saved).unwrap()).unwrap();
    assert_eq!(stdout_of(&fixture.cli(&["authority", "inspect", fixture::BUNDLE])), format!("{expected}\n"));

    let templated = fixture.cli(&["run", fixture::BUNDLE, "--output", "json"]);
    let hand_saved = fixture::lattice(&plain_config, &["run", fixture::BUNDLE, "--output", "json"]);
    assert_eq!(templated.stdout, hand_saved.stdout, "same run identity and summary bytes");
    assert_eq!(templated.status.code(), hand_saved.status.code());
    let show =
        |config: &std::path::Path| stdout_of(&fixture::lattice(config, &["runs", "show", "0", "--output", "json"]));
    let (templated_report, hand_report) = (show(&fixture.config), show(&plain_config));
    assert_eq!(timeless(&templated_report), timeless(&hand_report));
    assert!(!templated_report.contains("\"inputs\""), "inputless reports keep their shape");
    assert!(fixture.store().load_run_inputs(lattice::engine::RunId(0)).unwrap().is_none());
    let records = fixture.store().list_runs(4).unwrap();
    let keys = serde_json::to_value(&records[0]).unwrap().as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    let expected_keys = [
        "cache_hits",
        "failures",
        "finished_epoch_ms",
        "node_count",
        "owner",
        "run_id",
        "started_epoch_ms",
        "workflow_name",
    ];
    assert_eq!(keys, expected_keys);
}

struct FailingAuthority;

impl lattice::engine::effect::execution::RunContextProvider for FailingAuthority {
    fn load(
        &self,
        _run_id: lattice::engine::RunId,
        _store: Option<lattice::store::Store>,
    ) -> Result<lattice::engine::effect::execution::RunContext, lattice::engine::effect::execution::Error> {
        Err(lattice::engine::effect::execution::Error::AuthoritySource)
    }
}

// r[verify lattice.workflow_templates.run_inputs.record]
#[tokio::test]
async fn an_orphaned_input_record_is_never_listed_or_shown_as_a_run() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let admitted = admit_ok(&fixture, &store, &["format=json"]);
    let failed = admitted.run_with_authority_provider(&store, &FailingAuthority).await;
    assert!(matches!(failed, Err(lattice::headless::HeadlessRunError::Validation(_))), "{failed:?}");
    let orphan = lattice::engine::RunId(0);
    assert!(store.load_run_inputs(orphan).unwrap().is_some(), "the reserved id keeps its input record");
    assert!(store.list_runs(8).unwrap().is_empty(), "the orphan is never listed as a run");
    assert_eq!(store.next_run_id().unwrap(), lattice::engine::RunId(1), "its id is never reused");
    drop(store);
    let shown = lattice::run::shell::inspect_path(&fixture.store_path(), orphan);
    assert!(matches!(shown, Err(lattice::run::shell::Error::NotFound(id)) if id == orphan));
}

#[test]
fn bound_inputs_compose_with_allow_local_effects_root_and_resume_fail_closed() {
    let fixture = Fixture::with_workflow(fixture::PARAMS, |marker| {
        let mut workflow = fixture::template_workflow(marker);
        // Add a second gated stage verifying resume + --root composition without mutating bound workflow env.
        let gated_stage = workflow.add_shell_node(
            "gated-stage",
            format!(
                "test -f '{gate}' && printf 'gate-open'",
                gate = marker.with_extension("gate").display()
            ),
        );
        let probe = workflow.graph.nodes().find(|node| node.label == fixture::PROBE).expect("probe").id;
        let probe_stdout = workflow.graph.node(probe).expect("probe").output_ports[0].id;
        let gate_stdin = workflow.graph.node(gated_stage).expect("gated_stage").input_ports[0].id;
        workflow.graph.add_edge(probe_stdout, gate_stdin).expect("edge probe->gated_stage");
        workflow
    });
    let gate_file = fixture.marker.with_extension("gate");
    let custom_root = fixture.dir.path().join("custom-root");
    std::fs::create_dir_all(&custom_root).expect("custom root dir");
    let root_arg = format!("workspace={}", custom_root.display());

    // 1. Fail-closed (H5): --input without --allow-local-effects (and no authority profile)
    //    must fail closed BEFORE reserving a run id or writing any RUN_INPUTS row.
    let no_auth = fixture.cli(&["run", fixture::BUNDLE, "--input", "format=json", "--output", "json"]);
    assert!(!no_auth.status.success(), "must fail closed without --allow-local-effects");
    assert!(!fixture.marker.exists(), "no local effect should execute without authority");
    assert!(fixture.store().list_runs(32).unwrap().is_empty(), "no run record should be written");
    assert!(
        fixture.store().load_run_inputs(lattice::engine::RunId(0)).unwrap().is_none(),
        "zero RUN_INPUTS rows must be written when --allow-local-effects is missing"
    );

    // 2. Fail-closed (H3): --env LATTICE_PARAM_* is unconditionally rejected EVEN when --input is omitted.
    let clobber_without_input = fixture.cli(&[
        "run",
        fixture::BUNDLE,
        "--allow-local-effects",
        "--env",
        "LATTICE_PARAM_FORMAT=text",
    ]);
    assert!(
        !clobber_without_input.status.success(),
        "--env LATTICE_PARAM_* must be refused even when --input is omitted"
    );
    assert!(
        String::from_utf8_lossy(&clobber_without_input.stderr).contains("LATTICE_PARAM_FORMAT"),
        "stderr={}",
        String::from_utf8_lossy(&clobber_without_input.stderr)
    );
    assert!(fixture.store().list_runs(32).unwrap().is_empty(), "refused env override must not record a run");

    // 3. Fail-closed (H4a): --env (even non-LATTICE_PARAM_*) cannot be combined with --input because
    //    mutating shell env after template admission would drift the bound workflow revision.
    let env_with_input = fixture.cli(&[
        "run",
        fixture::BUNDLE,
        "--input",
        "format=json",
        "--allow-local-effects",
        "--env",
        "CLI_EXTRA=from-cli",
    ]);
    assert!(!env_with_input.status.success(), "--env alongside --input must be refused to prevent revision drift");
    assert!(
        String::from_utf8_lossy(&env_with_input.stderr).contains("bound workflow revision drift"),
        "stderr={}",
        String::from_utf8_lossy(&env_with_input.stderr)
    );
    assert!(fixture.store().list_runs(32).unwrap().is_empty());
    assert!(fixture.store().load_run_inputs(lattice::engine::RunId(0)).unwrap().is_none());

    // 4. --input + --allow-local-effects + --root runs probe & marker, then fails on
    //    gated-stage because gate_file does not exist yet. Run id 0 must still be the first reserved id!
    let first = fixture.cli(&[
        "run",
        fixture::BUNDLE,
        "--input",
        "format=json",
        "--input",
        "count=3",
        "--input",
        &format!("target={DISTINCT_VALUE}"),
        "--allow-local-effects",
        "--root",
        &root_arg,
        "--output",
        "json",
    ]);
    assert!(
        !first.status.success(),
        "first run should fail on gated stage; stdout={} stderr={}",
        stdout_of(&first),
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(fixture.marker.exists(), "--allow-local-effects must execute probe & marker");
    let first_summary: serde_json::Value = serde_json::from_slice(&first.stdout).expect("first summary json");
    let first_run_id = first_summary["run_id"].as_u64().expect("first run id");
    assert_eq!(first_run_id, 0, "prior pre-execution refusals must never have burned run id 0");
    assert_eq!(first_summary["failures"].as_u64(), Some(1));
    assert!(
        fixture.store().load_run_inputs(lattice::engine::RunId(first_run_id)).unwrap().is_some(),
        "bound run with --allow-local-effects must still record its RunInputRecord"
    );

    // 5. Fail-closed: --resume with DIFFERENT --input values must be refused before reserving a run.
    let mismatched_resume = fixture.cli(&[
        "run",
        fixture::BUNDLE,
        "--input",
        "format=text",
        "--input",
        "count=3",
        "--input",
        &format!("target={DISTINCT_VALUE}"),
        "--allow-local-effects",
        "--resume",
        &first_run_id.to_string(),
    ]);
    assert!(!mismatched_resume.status.success(), "mismatched --input on --resume must fail closed");
    assert!(
        String::from_utf8_lossy(&mismatched_resume.stderr).contains("different template inputs"),
        "stderr={}",
        String::from_utf8_lossy(&mismatched_resume.stderr)
    );

    // 6. Fail-closed (H5): --input + --resume WITHOUT --allow-local-effects must fail BEFORE reserving run id 1.
    let resume_no_auth = fixture.cli(&[
        "run",
        fixture::BUNDLE,
        "--input",
        "format=json",
        "--input",
        "count=3",
        "--input",
        &format!("target={DISTINCT_VALUE}"),
        "--resume",
        &first_run_id.to_string(),
    ]);
    assert!(!resume_no_auth.status.success(), "bound resume without authority must fail closed");
    assert!(
        fixture.store().load_run_inputs(lattice::engine::RunId(1)).unwrap().is_none(),
        "missing --allow-local-effects on bound --resume must not leave an orphaned RUN_INPUTS row"
    );

    // 7. Unblock gate_file and resume with the EXACT matching --input + --allow-local-effects + --root!
    std::fs::write(&gate_file, "ready").expect("write gate file");
    let resumed = fixture.cli(&[
        "run",
        fixture::BUNDLE,
        "--input",
        "format=json",
        "--input",
        "count=3",
        "--input",
        &format!("target={DISTINCT_VALUE}"),
        "--allow-local-effects",
        "--root",
        &root_arg,
        "--resume",
        &first_run_id.to_string(),
        "--output",
        "json",
    ]);
    assert!(
        resumed.status.success(),
        "resumed bound run failed; stdout={} stderr={}",
        stdout_of(&resumed),
        String::from_utf8_lossy(&resumed.stderr)
    );
    let resumed_summary: serde_json::Value = serde_json::from_slice(&resumed.stdout).expect("resumed summary json");
    let resumed_run_id = lattice::engine::RunId(resumed_summary["run_id"].as_u64().expect("resumed run id"));
    assert_eq!(resumed_run_id, lattice::engine::RunId(1), "run id 1 was not burned by preflight refusals");
    assert_eq!(resumed_summary["failures"].as_u64(), Some(0));
    assert!(
        resumed_summary["cache_hits"].as_u64().unwrap_or(0) >= 2,
        "probe and marker should be restored from resume checkpoint: {resumed_summary}"
    );
    let details = fixture.store().load_run_details(resumed_run_id).unwrap().expect("resumed details");
    let saw_gate = details
        .nodes
        .iter()
        .flat_map(|node| &node.outputs)
        .any(|output| output.text.trim() == "gate-open");
    assert!(saw_gate, "gated stage must complete on resumed bound run; details={details:?}");
    let shown = fixture.cli(&["runs", "show", &resumed_run_id.0.to_string(), "--output", "json"]);
    assert!(shown.status.success());
    assert!(!stdout_of(&shown).contains("zzdistinctzz"), "input values remain omitted in runs show");
    let shown_json: serde_json::Value = serde_json::from_slice(&shown.stdout).expect("runs show json");
    assert!(shown_json["inputs"]["values"].as_str().is_some_and(|v| v.starts_with("b3:")));
}

#[test]
fn pre_execution_missing_local_effects_writes_zero_run_inputs_and_burns_no_run_id() {
    let fixture = Fixture::new();
    let output = fixture.cli(&["run", fixture::BUNDLE, "--input", "format=json", "--output", "json"]);
    assert!(!output.status.success(), "effectful bound run without --allow-local-effects must fail");
    assert!(!fixture.marker.exists(), "no local effect may execute");
    let store = fixture.store();
    assert!(store.list_runs(16).unwrap().is_empty(), "no run record written");
    assert!(store.load_run_inputs(lattice::engine::RunId(0)).unwrap().is_none(), "no RUN_INPUTS row written");
    assert_eq!(store.next_run_id().unwrap(), lattice::engine::RunId(0), "run id 0 was never burned");
}
