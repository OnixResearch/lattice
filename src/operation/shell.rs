#![allow(
    unknown_lints,
    assertion_density,
    reason = "the imperative operation shell uses explicit fail-closed branches and direct authority tests"
)]

const LOCAL_AUTHORITY_RUN_DOMAIN: &[u8] = b"lattice.operation-local-run.v1";
const LOCAL_AUTHORITY_DOMAIN: &[u8] = b"lattice.operation-local-read-only-authority.v1";
const LOCAL_MUTATION_AUTHORITY_RUN_DOMAIN: &[u8] = b"lattice.operation-local-mutation-run.v1";
const LOCAL_MUTATION_AUTHORITY_DOMAIN: &[u8] = b"lattice.operation-local-mutation-authority.v1";
const LOCAL_AUTHORITY_CONTRACT: &str = "lattice-process";
const TYPED_OPERATION_EFFECT: &str = "lattice/operation";
const PROCESS_EXECUTE_ABILITY: &str = "process/execute";
const PROCESS_MUTATE_ABILITY: &str = "process/mutate";
const PROCESS_RESOURCE_PREFIX: &str = "lattice://process/";
const DIRECT_OPERATION_NODE_INDEX: u64 = 0;

/// Argument keys recognized as binding an explicit mutation approval digest in plan arguments.
pub const APPROVAL_DIGEST_ARGUMENT_KEYS: &[&str] =
    &["approval_token_digest", "mutation_approval_digest", "approval_digest"];

pub trait Clock {
    fn observe_epoch_millis(&self) -> i64;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn observe_epoch_millis(&self) -> i64 {
        self.observe_utc_datetime().timestamp_millis()
    }
}

#[allow(
    unknown_lints,
    ambient_clock,
    reason = "SystemClock is the sole shell clock adapter; domain operations depend on the injected Clock port"
)]
impl SystemClock {
    pub fn observe_utc_datetime(&self) -> chrono::DateTime<chrono::Utc> {
        chrono::Utc::now()
    }

    pub fn observe_monotonic_instant(&self) -> std::time::Instant {
        std::time::Instant::now()
    }
}

#[derive(Debug, Clone)]
pub struct LocalReadOnlyAuthorityProvider {
    plan_identity: String,
    expected_payload: String,
    expected_resource: String,
    expected_ability: &'static str,
    admitted_roots: std::collections::BTreeMap<String, std::path::PathBuf>,
}

impl LocalReadOnlyAuthorityProvider {
    pub fn new(
        catalog: &super::model::ValidatedCatalog,
        instance: &super::model::ValidatedInstance,
        plan: &super::model::InvocationPlan,
    ) -> Result<Self, super::Error> {
        Self::new_with_roots(catalog, instance, plan, std::collections::BTreeMap::new())
    }

    pub fn new_with_roots(
        catalog: &super::model::ValidatedCatalog,
        instance: &super::model::ValidatedInstance,
        plan: &super::model::InvocationPlan,
        admitted_roots: std::collections::BTreeMap<String, std::path::PathBuf>,
    ) -> Result<Self, super::Error> {
        admit_local_provider(catalog, instance, plan, false, &[], admitted_roots, None)
    }

    pub fn new_for_pack(
        catalog: &super::model::ValidatedCatalog,
        instance: &super::model::ValidatedInstance,
        plan: &super::model::InvocationPlan,
        pack_bindings: &[super::model::AdmittedPackBinding],
    ) -> Result<Self, super::Error> {
        Self::new_for_pack_with_timeout(catalog, instance, plan, pack_bindings, None)
    }

    pub fn new_for_pack_with_timeout(
        catalog: &super::model::ValidatedCatalog,
        instance: &super::model::ValidatedInstance,
        plan: &super::model::InvocationPlan,
        pack_bindings: &[super::model::AdmittedPackBinding],
        timeout_secs_override: Option<u64>,
    ) -> Result<Self, super::Error> {
        admit_local_provider(
            catalog,
            instance,
            plan,
            false,
            pack_bindings,
            std::collections::BTreeMap::new(),
            timeout_secs_override,
        )
    }
}

/// Explicit single-plan local mutation grant (for local-mutation methods such as
/// `mantle.workspace:build`).
#[derive(Debug, Clone)]
pub struct LocalMutationAuthorityProvider {
    inner: LocalReadOnlyAuthorityProvider,
}

impl LocalMutationAuthorityProvider {
    pub fn new(
        catalog: &super::model::ValidatedCatalog,
        instance: &super::model::ValidatedInstance,
        plan: &super::model::InvocationPlan,
    ) -> Result<Self, super::Error> {
        Self::new_with_roots(catalog, instance, plan, std::collections::BTreeMap::new())
    }

    pub fn new_with_roots(
        catalog: &super::model::ValidatedCatalog,
        instance: &super::model::ValidatedInstance,
        plan: &super::model::InvocationPlan,
        admitted_roots: std::collections::BTreeMap<String, std::path::PathBuf>,
    ) -> Result<Self, super::Error> {
        Ok(Self {
            inner: admit_local_provider(catalog, instance, plan, true, &[], admitted_roots, None)?,
        })
    }
}

fn apply_timeout_secs_override(
    process: &mut crate::agent_node::ProcessRequest,
    timeout_secs_override: Option<u64>,
) -> Result<(), &'static str> {
    if let Some(secs) = timeout_secs_override {
        if secs == 0 {
            return Err("operation timeout_secs override must be greater than zero");
        }
        process.timeout_secs = process.timeout_secs.min(secs);
    }
    Ok(())
}

fn admit_local_provider(
    catalog: &super::model::ValidatedCatalog,
    instance: &super::model::ValidatedInstance,
    plan: &super::model::InvocationPlan,
    allow_mutation: bool,
    pack_bindings: &[super::model::AdmittedPackBinding],
    admitted_roots: std::collections::BTreeMap<String, std::path::PathBuf>,
    timeout_secs_override: Option<u64>,
) -> Result<LocalReadOnlyAuthorityProvider, super::Error> {
    super::planning::validate_plan_admission_with_pack_bindings(plan, catalog, instance, pack_bindings)?;
    if crate::render::operation::uses_runtime(plan) {
        return Err(super::Error::Invalid(
            "render mutations require the configured graph effect authority, not a local grant".to_string(),
        ));
    }
    let is_catalog_mutation = catalog_method(catalog, plan)?.side_effect == super::model::SideEffectClass::Mutation;
    let is_mutating = is_catalog_mutation || super::runtime::is_mutating_plan(plan);
    if !allow_mutation && is_mutating {
        return Err(super::Error::Invalid(
            "mutating operations require explicit local mutation authority, not the local read-only grant".to_string(),
        ));
    }
    let mut process = super::runtime::process_request_plan_with_pack_bindings(plan, &admitted_roots, pack_bindings)
        .map_err(|observation| super::Error::Invalid(observation.diagnostic))?;
    apply_timeout_secs_override(&mut process, timeout_secs_override)
        .map_err(|message| super::Error::Invalid(message.to_string()))?;
    let expected_ability = if is_mutating {
        PROCESS_MUTATE_ABILITY
    } else {
        PROCESS_EXECUTE_ABILITY
    };
    Ok(LocalReadOnlyAuthorityProvider {
        plan_identity: plan.identity.clone(),
        expected_payload: crate::engine::effect::runtime::process_plan_identity(&process),
        expected_resource: format!("{PROCESS_RESOURCE_PREFIX}{DIRECT_OPERATION_NODE_INDEX}"),
        expected_ability,
        admitted_roots,
    })
}

impl crate::engine::effect::execution::RunContextProvider for LocalMutationAuthorityProvider {
    fn load(
        &self,
        run_id: crate::engine::executor::RunId,
        store: Option<crate::store::Store>,
    ) -> Result<crate::engine::effect::execution::RunContext, crate::engine::effect::execution::Error> {
        let run_number = run_id.0.to_string();
        let run_reference = crate::engine::effect::authority::blake3_reference(LOCAL_AUTHORITY_RUN_DOMAIN, &[
            run_number.as_str(),
            self.inner.plan_identity.as_str(),
        ]);
        let authority_reference =
            crate::engine::effect::authority::blake3_reference(LOCAL_MUTATION_AUTHORITY_DOMAIN, &[self
                .inner
                .plan_identity
                .as_str()]);
        build_local_run_context(store, LocalRunContextSpec {
            run_reference,
            authority_reference,
            expected_payload: self.inner.expected_payload.clone(),
            expected_resource: self.inner.expected_resource.clone(),
            expected_ability: self.inner.expected_ability,
            admitted_roots: self.inner.admitted_roots.clone(),
        })
    }
}

/// Explicit opt-in authority provider for an admitted mutating operation bound to
/// a canonical BLAKE3 approval digest that matches the digest carried in the
/// invocation plan's arguments.
#[derive(Debug, Clone)]
pub struct ApprovalBoundMutationAuthorityProvider {
    plan_identity: String,
    approval_digest: String,
    expected_payload: String,
    expected_resource: String,
    expected_ability: &'static str,
}

impl ApprovalBoundMutationAuthorityProvider {
    pub fn new(
        catalog: &super::model::ValidatedCatalog,
        instance: &super::model::ValidatedInstance,
        plan: &super::model::InvocationPlan,
        pack_bindings: &[super::model::AdmittedPackBinding],
        approval_digest: &str,
    ) -> Result<Self, super::Error> {
        Self::new_with_timeout(catalog, instance, plan, pack_bindings, approval_digest, None)
    }

    pub fn new_with_timeout(
        catalog: &super::model::ValidatedCatalog,
        instance: &super::model::ValidatedInstance,
        plan: &super::model::InvocationPlan,
        pack_bindings: &[super::model::AdmittedPackBinding],
        approval_digest: &str,
        timeout_secs_override: Option<u64>,
    ) -> Result<Self, super::Error> {
        if !super::identity::validate(approval_digest) {
            return Err(super::Error::Invalid(
                "mutation approval digest must be a canonical BLAKE3 identity (b3:<64 lowercase hex>)".to_string(),
            ));
        }
        if !super::runtime::pack::uses_runtime(plan)
            || !pack_bindings.iter().any(|binding| super::runtime::pack::plan_matches_binding(plan, binding))
        {
            return Err(super::Error::Invalid(
                "approval-bound mutation authority is restricted to admitted generic operation packs".to_string(),
            ));
        }
        super::planning::validate_plan_admission_with_pack_bindings(plan, catalog, instance, pack_bindings)?;
        if crate::render::operation::uses_runtime(plan) {
            return Err(super::Error::Invalid(
                "render mutations require the configured graph effect authority, not a pack mutation grant".to_string(),
            ));
        }
        let method = catalog_method(catalog, plan)?;
        if method.side_effect != super::model::SideEffectClass::Mutation {
            return Err(super::Error::Invalid(
                "approval-bound mutation authority may only be granted to methods declaring side_effect = \"mutation\""
                    .to_string(),
            ));
        }
        if !method.arguments.deny_unknown_fields {
            return Err(super::Error::Invalid(
                "mutating pack methods must set deny_unknown_fields = true on argument contracts".to_string(),
            ));
        }
        verify_mutation_approval_binding(plan, &method.arguments, approval_digest)?;
        let mut process = super::runtime::process_request_plan_with_pack_bindings(
            plan,
            &std::collections::BTreeMap::new(),
            pack_bindings,
        )
        .map_err(|observation| super::Error::Invalid(observation.diagnostic))?;
        apply_timeout_secs_override(&mut process, timeout_secs_override)
            .map_err(|message| super::Error::Invalid(message.to_string()))?;
        let expected_ability = if super::runtime::is_mutating_plan(plan) {
            PROCESS_MUTATE_ABILITY
        } else {
            PROCESS_EXECUTE_ABILITY
        };
        Ok(Self {
            plan_identity: plan.identity.clone(),
            approval_digest: approval_digest.to_string(),
            expected_payload: crate::engine::effect::runtime::process_plan_identity(&process),
            expected_resource: format!("{PROCESS_RESOURCE_PREFIX}{DIRECT_OPERATION_NODE_INDEX}"),
            expected_ability,
        })
    }
}

pub fn verify_mutation_approval_binding(
    plan: &super::model::InvocationPlan,
    arguments_contract: &super::model::RecordContract,
    approval_digest: &str,
) -> Result<(), super::Error> {
    if !super::identity::validate(approval_digest) {
        return Err(super::Error::Invalid("mutation approval digest must be a canonical BLAKE3 identity".to_string()));
    }
    if !arguments_contract.deny_unknown_fields {
        return Err(super::Error::Invalid(
            "mutating method argument contract must set deny_unknown_fields = true".to_string(),
        ));
    }
    let declared_approval_fields = arguments_contract
        .fields
        .iter()
        .filter(|field| super::schema::is_approval_digest_key(&field.name))
        .collect::<Vec<_>>();
    if declared_approval_fields.len() != 1
        || !declared_approval_fields[0].required
        || !super::schema::field_is_valid_mutation_approval_digest(declared_approval_fields[0])
    {
        return Err(super::Error::Invalid(
            "mutating method must declare exactly one required bounded string approval digest field".to_string(),
        ));
    }
    let declared_key = declared_approval_fields[0].name.as_str();
    let mut matched_field_count = 0usize;
    for key in APPROVAL_DIGEST_ARGUMENT_KEYS {
        if let Some(value) = plan.arguments.get(*key) {
            if *key != declared_key {
                return Err(super::Error::Invalid(
                    "mutation approval digest key in plan arguments is not declared in method contract".to_string(),
                ));
            }
            let Some(bound) = value.as_str() else {
                return Err(super::Error::Invalid(
                    "mutation approval digest bound in plan arguments must be a string".to_string(),
                ));
            };
            if bound != approval_digest {
                return Err(super::Error::Invalid(
                    "mutation approval digest does not match the digest bound in plan arguments".to_string(),
                ));
            }
            matched_field_count = matched_field_count.saturating_add(1);
        }
    }
    if matched_field_count != 1 {
        return Err(super::Error::Invalid(
            "mutating operation plan arguments must bind exactly one mutation approval digest".to_string(),
        ));
    }
    Ok(())
}

fn catalog_method<'a>(
    catalog: &'a super::model::ValidatedCatalog,
    plan: &super::model::InvocationPlan,
) -> Result<&'a super::model::Method, super::Error> {
    let operation_type = catalog
        .types
        .get(&plan.type_id)
        .ok_or_else(|| super::Error::Invalid("operation type is absent from catalog".to_string()))?;
    operation_type
        .definition
        .methods
        .iter()
        .find(|method| method.name == plan.method)
        .ok_or_else(|| super::Error::Invalid("operation method is absent from catalog".to_string()))
}

impl crate::engine::effect::execution::RunContextProvider for LocalReadOnlyAuthorityProvider {
    fn load(
        &self,
        run_id: crate::engine::executor::RunId,
        store: Option<crate::store::Store>,
    ) -> Result<crate::engine::effect::execution::RunContext, crate::engine::effect::execution::Error> {
        let run_number = run_id.0.to_string();
        let run_reference = crate::engine::effect::authority::blake3_reference(LOCAL_AUTHORITY_RUN_DOMAIN, &[
            run_number.as_str(),
            self.plan_identity.as_str(),
        ]);
        let authority_reference =
            crate::engine::effect::authority::blake3_reference(LOCAL_AUTHORITY_DOMAIN, &[self.plan_identity.as_str()]);
        build_local_run_context(store, LocalRunContextSpec {
            run_reference,
            authority_reference,
            expected_payload: self.expected_payload.clone(),
            expected_resource: self.expected_resource.clone(),
            expected_ability: self.expected_ability,
            admitted_roots: self.admitted_roots.clone(),
        })
    }
}

impl crate::engine::effect::execution::RunContextProvider for ApprovalBoundMutationAuthorityProvider {
    fn load(
        &self,
        run_id: crate::engine::executor::RunId,
        store: Option<crate::store::Store>,
    ) -> Result<crate::engine::effect::execution::RunContext, crate::engine::effect::execution::Error> {
        let Some(ref store_ref) = store else {
            return Err(crate::engine::effect::execution::Error::AuthoritySource);
        };
        store_ref
            .verify_or_claim_mutation_approval(&self.approval_digest, &self.plan_identity, run_id)
            .map_err(|_| crate::engine::effect::execution::Error::AuthoritySource)?;
        let run_number = run_id.0.to_string();
        let run_reference = crate::engine::effect::authority::blake3_reference(LOCAL_MUTATION_AUTHORITY_RUN_DOMAIN, &[
            run_number.as_str(),
            self.plan_identity.as_str(),
            self.approval_digest.as_str(),
        ]);
        let authority_reference =
            crate::engine::effect::authority::blake3_reference(LOCAL_MUTATION_AUTHORITY_DOMAIN, &[
                self.plan_identity.as_str(),
                self.approval_digest.as_str(),
            ]);
        build_local_run_context(store, LocalRunContextSpec {
            run_reference,
            authority_reference,
            expected_payload: self.expected_payload.clone(),
            expected_resource: self.expected_resource.clone(),
            expected_ability: self.expected_ability,
            admitted_roots: std::collections::BTreeMap::new(),
        })
    }
}

struct LocalRunContextSpec {
    run_reference: String,
    authority_reference: String,
    expected_payload: String,
    expected_resource: String,
    expected_ability: &'static str,
    admitted_roots: std::collections::BTreeMap<String, std::path::PathBuf>,
}

fn build_local_run_context(
    store: Option<crate::store::Store>,
    spec: LocalRunContextSpec,
) -> Result<crate::engine::effect::execution::RunContext, crate::engine::effect::execution::Error> {
    let attempts: Box<dyn crate::engine::effect::dispatch::EffectAttemptStore> = match store {
        Some(store) => Box::new(crate::engine::effect::execution::StoreAttempts::new(store)),
        None => Box::new(crate::engine::effect::execution::UnavailableAttempts),
    };
    let dispatch = crate::engine::effect::dispatch::Shell::new(
        Box::new(LocalAuthorityFacts {
            authority_ref: spec.authority_reference.clone(),
            expected_payload: spec.expected_payload,
            expected_resource: spec.expected_resource,
            expected_ability: spec.expected_ability,
        }),
        Box::new(NoScopeSnapshot),
        attempts,
        Box::new(crate::engine::effect::runtime::ConfiguredRoots::new_with_paths(
            std::collections::BTreeMap::new(),
            spec.admitted_roots,
        )),
    );
    Ok(crate::engine::effect::execution::RunContext::new(
        crate::engine::effect::authority::RunIdentity::new(spec.run_reference)?,
        crate::engine::effect::authority::AuthorityIdentity::new(spec.authority_reference)?,
        crate::engine::effect::authority::CollaborationScopeBinding::Unscoped,
        std::sync::Arc::new(dispatch),
    ))
}

struct LocalAuthorityFacts {
    authority_ref: String,
    expected_payload: String,
    expected_resource: String,
    expected_ability: &'static str,
}

impl crate::engine::effect::dispatch::AuthorityFactsProvider for LocalAuthorityFacts {
    fn load(
        &self,
        binding: &crate::engine::effect::authority::IntentBinding,
    ) -> Result<crate::engine::effect::authority::AuthorizationFacts, crate::engine::effect::dispatch::Error> {
        let is_operation_exact = binding.operation.as_str() == TYPED_OPERATION_EFFECT;
        let is_ability_exact = binding.ability.as_str() == self.expected_ability;
        let is_resource_exact = binding.resource.as_str() == self.expected_resource;
        let is_payload_exact = binding.payload.as_str() == self.expected_payload;
        let is_operation_and_ability_exact = is_operation_exact && is_ability_exact;
        let is_resource_and_payload_exact = is_resource_exact && is_payload_exact;
        let is_binding_exact = is_operation_and_ability_exact && is_resource_and_payload_exact;
        if !is_binding_exact {
            return Err(crate::engine::effect::dispatch::Error::AuthorityDenied);
        }
        Ok(crate::engine::effect::authority::AuthorizationFacts {
            binding: binding.clone(),
            evidence: crate::engine::effect::authority::Evidence::LocalOperator(
                crate::engine::effect::authority::LocalOperatorGrant {
                    authority_ref: self.authority_ref.clone(),
                    operation: TYPED_OPERATION_EFFECT.to_string(),
                    request: basalt::authority_core::AuthorityRequest {
                        contract_id: LOCAL_AUTHORITY_CONTRACT.to_string(),
                        resource: self.expected_resource.clone(),
                        ability: self.expected_ability.to_string(),
                        request_ref: binding.request.as_str().to_string(),
                    },
                },
            ),
            trusted_policy_ref: crate::engine::effect::dispatch::trusted_policy_ref(LOCAL_AUTHORITY_CONTRACT),
            scope_requirement: crate::engine::effect::authority::ScopeRequirement::UnscopedPermitted,
            scope_snapshot: None,
            revocation: crate::engine::effect::authority::RevocationDisposition::Current,
        })
    }
}

struct NoScopeSnapshot;

impl crate::engine::effect::dispatch::ScopeSnapshotProvider for NoScopeSnapshot {
    fn load_current(
        &self,
        _binding: &crate::engine::effect::authority::IntentBinding,
    ) -> Result<Option<crate::engine::effect::authority::ScopeSnapshotFacts>, crate::engine::effect::dispatch::Error>
    {
        Ok(None)
    }
}

pub struct DirectRunRequest<'a> {
    pub store: &'a crate::store::Store,
    pub plan: &'a super::model::InvocationPlan,
    pub authority_provider: &'a dyn crate::engine::effect::execution::RunContextProvider,
    pub process: &'a crate::process::core::RuntimeConfig,
    pub credentials: &'a dyn crate::credentials::CredentialProvider,
    pub clock: &'a dyn Clock,
    pub cancellation: Option<&'a std::sync::atomic::AtomicBool>,
    pub pack_bindings: &'a [super::model::AdmittedPackBinding],
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DirectRunOptions<'a> {
    pub storage_key: Option<&'a str>,
    pub timeout_secs_override: Option<u64>,
}

pub fn run_direct(request: DirectRunRequest<'_>) -> Result<super::run_model::DirectRunResult, super::Error> {
    run_direct_with_options(request, DirectRunOptions::default())
}

pub fn run_direct_with_options(
    request: DirectRunRequest<'_>,
    options: DirectRunOptions<'_>,
) -> Result<super::run_model::DirectRunResult, super::Error> {
    super::planning::validate_plan_identity(request.plan)?;
    if options.timeout_secs_override == Some(0) {
        return Err(super::Error::Invalid("operation timeout_secs override must be greater than zero".to_string()));
    }
    let storage_key = options.storage_key.unwrap_or(request.plan.identity.as_str());
    let started = request
        .store
        .begin_operation_run_for_key(request.plan, storage_key, request.clock.observe_epoch_millis())
        .map_err(|error| super::Error::Store(error.to_string()))?;
    debug_assert_eq!(started.state, super::run_model::RunState::Started);
    let observation = match super::backend::admit_dispatch(request.plan, &started.backend_attempt) {
        Ok(()) => execute_authorized(&request, started.run_id, options.timeout_secs_override),
        Err(_) => super::runtime::backend_denied("operation backend route changed after durable admission"),
    };
    let terminal = started.finished(&observation, request.clock.observe_epoch_millis());
    request
        .store
        .finish_operation_run_for_key(storage_key, &terminal)
        .map_err(|error| super::Error::PostDispatchStore(error.to_string()))?;
    Ok(super::run_model::DirectRunResult {
        record: terminal,
        output: observation.output,
    })
}

fn execute_authorized(
    request: &DirectRunRequest<'_>,
    run_id: crate::engine::executor::RunId,
    timeout_secs_override: Option<u64>,
) -> super::runtime::Observation {
    let Ok((workflow, node_id)) = super::promotion::workflow_for_plan(request.plan, "direct-operation") else {
        return super::runtime::unknown("operation workflow admission failed");
    };
    let Ok(context) = request.authority_provider.load(run_id, Some(request.store.clone())) else {
        return super::runtime::unknown("operation authority context is unavailable");
    };
    let Ok(mut session) = crate::engine::effect::execution::Session::new(&workflow, &context) else {
        return super::runtime::unknown("operation authority machine admission failed");
    };
    if session.mark_ready(node_id).is_err() {
        return super::runtime::unknown("operation authority readiness transition failed");
    }
    let admitted_roots = session.dispatch().root_bindings();
    let mut process_request = match super::runtime::prepare_process_request_with_pack_bindings(
        request.plan,
        request.credentials,
        None,
        &admitted_roots,
        request.pack_bindings,
    ) {
        Ok(process_request) => process_request,
        Err(observation) => return observation,
    };
    if let Err(message) = apply_timeout_secs_override(&mut process_request.process, timeout_secs_override) {
        return super::runtime::backend_denied(message);
    }
    let payload = crate::engine::effect::runtime::process_plan_identity(&process_request.process);
    let binding = match session.bind_effect(node_id, &payload) {
        Ok(binding) => binding,
        Err(error) => {
            return super::runtime::unknown(&format!("operation authority denied the effect transition: {error}"));
        }
    };
    let dispatch = session.dispatch();
    let http = crate::http::NativeHttpClient;
    let runtime = match request.cancellation {
        Some(cancellation) => crate::engine::effect::runtime::Adapters::new_with_cancellation(
            dispatch,
            &http,
            request.process,
            cancellation,
        ),
        None => crate::engine::effect::runtime::Adapters::new(dispatch, &http, request.process),
    };
    let observation = match dispatch.dispatch(&runtime, binding, &process_request) {
        Ok(Ok(output)) => {
            super::runtime::classify_process_output(request.plan, output, &process_request.secret_values, None)
                .unwrap_or_else(std::convert::identity)
        }
        Ok(Err(error)) => super::runtime::process_failure(error),
        Err(error) => {
            super::runtime::unknown(&format!("operation authorized process outcome is unavailable: {error:?}"))
        }
    };
    let status = observation_node_status(&observation);
    if session.finish(node_id, &status).is_err() {
        return super::runtime::unknown("operation authority terminal transition failed");
    }
    observation
}

fn observation_node_status(observation: &super::runtime::Observation) -> crate::engine::executor::NodeStatus {
    match observation.class {
        super::runtime::ObservationClass::Completed => crate::engine::executor::NodeStatus::Completed {
            outputs: std::collections::HashMap::new(),
            cached: false,
        },
        super::runtime::ObservationClass::DeterministicFailure | super::runtime::ObservationClass::Unknown => {
            crate::engine::executor::NodeStatus::Failed {
                error: observation.diagnostic.clone(),
            }
        }
    }
}

pub fn environment_provider_for_plan(
    plan: &super::model::InvocationPlan,
) -> crate::credentials::EnvironmentCredentialProvider {
    let keys = plan
        .credentials
        .values()
        .filter(|reference| reference.provider == "env")
        .map(|reference| reference.key.clone())
        .collect::<Vec<_>>();
    crate::credentials::EnvironmentCredentialProvider::from_current_env(&keys)
}
