#![allow(
    unknown_lints,
    assertion_density,
    reason = "the imperative operation shell uses explicit fail-closed branches and direct authority tests"
)]

const LOCAL_AUTHORITY_RUN_DOMAIN: &[u8] = b"lattice.operation-local-run.v1";
const LOCAL_AUTHORITY_DOMAIN: &[u8] = b"lattice.operation-local-read-only-authority.v1";
const LOCAL_MUTATION_AUTHORITY_DOMAIN: &[u8] = b"lattice.operation-local-mutation-authority.v1";
const LOCAL_AUTHORITY_CONTRACT: &str = "lattice-process";
const TYPED_OPERATION_EFFECT: &str = "lattice/operation";
const PROCESS_EXECUTE_ABILITY: &str = "process/execute";
const PROCESS_MUTATE_ABILITY: &str = "process/mutate";
const PROCESS_RESOURCE_PREFIX: &str = "lattice://process/";
const DIRECT_OPERATION_NODE_INDEX: u64 = 0;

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
        admit_local_provider(catalog, instance, plan, false, admitted_roots)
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
            inner: admit_local_provider(catalog, instance, plan, true, admitted_roots)?,
        })
    }
}

fn admit_local_provider(
    catalog: &super::model::ValidatedCatalog,
    instance: &super::model::ValidatedInstance,
    plan: &super::model::InvocationPlan,
    allow_mutation: bool,
    admitted_roots: std::collections::BTreeMap<String, std::path::PathBuf>,
) -> Result<LocalReadOnlyAuthorityProvider, super::Error> {
    super::planning::validate_plan_admission(plan, catalog, instance)?;
    if crate::render::operation::uses_runtime(plan) {
        return Err(super::Error::Invalid(
            "render mutations require the configured graph effect authority, not a local grant".to_string(),
        ));
    }
    let is_catalog_mutation = catalog
        .types
        .get(&plan.type_id)
        .and_then(|ty| ty.definition.methods.iter().find(|method| method.name == plan.method))
        .is_some_and(|method| method.side_effect == super::model::SideEffectClass::Mutation);
    let is_mutating = is_catalog_mutation || super::runtime::mantle::is_mutating_plan(plan);
    if !allow_mutation && is_mutating {
        return Err(super::Error::Invalid(
            "mutating operations require explicit local mutation authority, not the local read-only grant".to_string(),
        ));
    }
    let process = super::runtime::process_request_plan_with_roots(plan, &admitted_roots)
        .map_err(|observation| super::Error::Invalid(observation.diagnostic))?;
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
        load_local_run_context(&self.inner, LOCAL_MUTATION_AUTHORITY_DOMAIN, run_id, store)
    }
}

impl crate::engine::effect::execution::RunContextProvider for LocalReadOnlyAuthorityProvider {
    fn load(
        &self,
        run_id: crate::engine::executor::RunId,
        store: Option<crate::store::Store>,
    ) -> Result<crate::engine::effect::execution::RunContext, crate::engine::effect::execution::Error> {
        load_local_run_context(self, LOCAL_AUTHORITY_DOMAIN, run_id, store)
    }
}

fn load_local_run_context(
    provider: &LocalReadOnlyAuthorityProvider,
    authority_domain: &'static [u8],
    run_id: crate::engine::executor::RunId,
    store: Option<crate::store::Store>,
) -> Result<crate::engine::effect::execution::RunContext, crate::engine::effect::execution::Error> {
    let attempts: Box<dyn crate::engine::effect::dispatch::EffectAttemptStore> = match store {
        Some(store) => Box::new(crate::engine::effect::execution::StoreAttempts::new(store)),
        None => Box::new(crate::engine::effect::execution::UnavailableAttempts),
    };
    let run_number = run_id.0.to_string();
    let run_reference = crate::engine::effect::authority::blake3_reference(LOCAL_AUTHORITY_RUN_DOMAIN, &[
        run_number.as_str(),
        provider.plan_identity.as_str(),
    ]);
    let authority_reference =
        crate::engine::effect::authority::blake3_reference(authority_domain, &[provider.plan_identity.as_str()]);
    let dispatch = crate::engine::effect::dispatch::Shell::new(
        Box::new(LocalAuthorityFacts {
            authority_domain,
            plan_identity: provider.plan_identity.clone(),
            expected_payload: provider.expected_payload.clone(),
            expected_resource: provider.expected_resource.clone(),
            expected_ability: provider.expected_ability,
        }),
        Box::new(NoScopeSnapshot),
        attempts,
        Box::new(crate::engine::effect::runtime::ConfiguredRoots::new_with_paths(
            std::collections::BTreeMap::new(),
            provider.admitted_roots.clone(),
        )),
    );
    Ok(crate::engine::effect::execution::RunContext::new(
        crate::engine::effect::authority::RunIdentity::new(run_reference)?,
        crate::engine::effect::authority::AuthorityIdentity::new(authority_reference)?,
        crate::engine::effect::authority::CollaborationScopeBinding::Unscoped,
        std::sync::Arc::new(dispatch),
    ))
}

struct LocalAuthorityFacts {
    authority_domain: &'static [u8],
    plan_identity: String,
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
        let authority_ref =
            crate::engine::effect::authority::blake3_reference(self.authority_domain, &[self.plan_identity.as_str()]);
        Ok(crate::engine::effect::authority::AuthorizationFacts {
            binding: binding.clone(),
            evidence: crate::engine::effect::authority::Evidence::LocalOperator(
                crate::engine::effect::authority::LocalOperatorGrant {
                    authority_ref,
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
}

pub fn run_direct(request: DirectRunRequest<'_>) -> Result<super::run_model::DirectRunResult, super::Error> {
    super::planning::validate_plan_identity(request.plan)?;
    let started = request
        .store
        .begin_operation_run(request.plan, request.clock.observe_epoch_millis())
        .map_err(|error| super::Error::Store(error.to_string()))?;
    debug_assert_eq!(started.state, super::run_model::RunState::Started);
    let observation = match super::backend::admit_dispatch(request.plan, &started.backend_attempt) {
        Ok(()) => execute_authorized(&request, started.run_id),
        Err(_) => super::runtime::backend_denied("operation backend route changed after durable admission"),
    };
    let terminal = started.finished(&observation, request.clock.observe_epoch_millis());
    request
        .store
        .finish_operation_run(&terminal)
        .map_err(|error| super::Error::Store(error.to_string()))?;
    Ok(super::run_model::DirectRunResult {
        record: terminal,
        output: observation.output,
    })
}

fn execute_authorized(
    request: &DirectRunRequest<'_>,
    run_id: crate::engine::executor::RunId,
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
    let process_request = match super::runtime::prepare_process_request_with_roots(
        request.plan,
        request.credentials,
        None,
        &admitted_roots,
    ) {
        Ok(process_request) => process_request,
        Err(observation) => return observation,
    };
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
    let status = match observation.class {
        super::runtime::ObservationClass::Completed => crate::engine::executor::NodeStatus::Completed {
            outputs: std::collections::HashMap::new(),
            cached: false,
        },
        super::runtime::ObservationClass::DeterministicFailure | super::runtime::ObservationClass::Unknown => {
            crate::engine::executor::NodeStatus::Failed {
                error: observation.diagnostic.clone(),
            }
        }
    };
    if session.finish(node_id, &status).is_err() {
        return super::runtime::unknown("operation authority terminal transition failed");
    }
    observation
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
