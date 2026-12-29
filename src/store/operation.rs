const OPERATION_RUN_NODE_ID: u64 = 0;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ConsumedApprovalRecord {
    approval_digest: String,
    invocation_identity: String,
    run_id: crate::engine::executor::RunId,
    observed_epoch_millis: i64,
}

fn extract_plan_approval_digest(plan: &crate::operation::InvocationPlan) -> Result<Option<&str>, StoreError> {
    let mut matched = None;
    for (key, value) in &plan.arguments {
        if !crate::operation::schema::is_approval_digest_key(key) {
            continue;
        }
        if plan.side_effect != crate::operation::model::SideEffectClass::Mutation {
            return Err(StoreError::Conflict(
                "read-only operation plan cannot bind or consume a mutation approval digest".to_string(),
            ));
        }
        let Some(digest) = value.as_str() else {
            return Err(StoreError::Conflict("mutation approval digest must be a string".to_string()));
        };
        if !crate::operation::identity::validate(digest) {
            return Err(StoreError::Conflict("mutation approval digest must be a canonical BLAKE3 identity".to_string()));
        }
        if matched.is_some() {
            return Err(StoreError::Conflict(
                "multiple mutation approval digests cannot be bound in one invocation plan".to_string(),
            ));
        }
        matched = Some(digest);
    }
    if matched.is_none()
        && plan.side_effect == crate::operation::model::SideEffectClass::Mutation
        && crate::operation::runtime::pack::uses_runtime(plan)
    {
        return Err(StoreError::Conflict(
            "mutating pack operation requires a bound mutation approval digest".to_string(),
        ));
    }
    Ok(matched)
}

fn insert_started_operation_run(
    transaction: &redb::WriteTransaction,
    plan: &crate::operation::InvocationPlan,
    storage_key: &str,
    bytes: &[u8],
) -> Result<(), StoreError> {
    // Symmetric unsettled-run invariant: any invocation (`plan.identity`) with a `Started` or
    // `Unknown` run — whether dispatched via CLI (`storage_key == plan.identity`) or via a
    // workflow read-only attempt (`storage_key != plan.identity`) — is indexed in
    // `OPERATION_UNSETTLED_RUNS` under `plan.identity` and blocks subsequent CLI or workflow
    // redispatches until that run settles deterministically (`Completed` or `Failed`).
    let mut table = transaction.open_table(OPERATION_RUNS).map_err(|error| StoreError::Table(error.to_string()))?;
    let mut unsettled =
        transaction.open_table(OPERATION_UNSETTLED_RUNS).map_err(|error| StoreError::Table(error.to_string()))?;
    if table.get(storage_key).map_err(|error| StoreError::Db(error.to_string()))?.is_some() {
        return Err(StoreError::Conflict("operation invocation already has durable run evidence".to_string()));
    }
    if unsettled.get(plan.identity.as_str()).map_err(|error| StoreError::Db(error.to_string()))?.is_some() {
        return Err(StoreError::Conflict(
            "operation invocation has an unsettled run and cannot be redispatched".to_string(),
        ));
    }
    if storage_key != plan.identity.as_str()
        && let Some(existing) = table.get(plan.identity.as_str()).map_err(|error| StoreError::Db(error.to_string()))?
    {
        let existing_record: crate::operation::RunRecord = deserialize(existing.value())?;
        if matches!(existing_record.state, crate::operation::RunState::Started | crate::operation::RunState::Unknown) {
            return Err(StoreError::Conflict(
                "operation invocation has an unsettled run and cannot be redispatched".to_string(),
            ));
        }
    }
    table.insert(storage_key, bytes).map_err(|error| StoreError::Db(error.to_string()))?;
    unsettled.insert(plan.identity.as_str(), bytes).map_err(|error| StoreError::Db(error.to_string()))?;
    Ok(())
}

impl Store {
    pub fn begin_operation_run(
        &self,
        plan: &crate::operation::InvocationPlan,
        observed_epoch_millis: i64,
    ) -> Result<crate::operation::RunRecord, StoreError> {
        self.begin_operation_run_for_key(plan, &plan.identity, observed_epoch_millis)
    }

    pub fn begin_operation_run_for_key(
        &self,
        plan: &crate::operation::InvocationPlan,
        storage_key: &str,
        observed_epoch_millis: i64,
    ) -> Result<crate::operation::RunRecord, StoreError> {
        crate::operation::planning::validate_plan_identity(plan)
            .map_err(|error| StoreError::Conflict(error.to_string()))?;
        if !crate::operation::identity::validate(storage_key) {
            return Err(StoreError::Conflict("operation run storage key must be a canonical BLAKE3 identity".to_string()));
        }
        if storage_key != plan.identity.as_str()
            && plan.side_effect != crate::operation::model::SideEffectClass::ReadOnly
        {
            return Err(StoreError::Conflict(
                "mutating operation runs cannot override the canonical invocation identity key".to_string(),
            ));
        }
        let approval_digest = extract_plan_approval_digest(plan)?;
        let transaction = self.db.begin_write().map_err(|error| StoreError::Db(error.to_string()))?;
        let run_id = reserve_run_id(&transaction)?;
        let record = crate::operation::RunRecord::started(plan, run_id, observed_epoch_millis);
        let bytes = serialize(&record)?;
        if let Some(digest) = approval_digest {
            let approval_record = ConsumedApprovalRecord {
                approval_digest: digest.to_string(),
                invocation_identity: plan.identity.clone(),
                run_id,
                observed_epoch_millis,
            };
            let approval_bytes = serialize(&approval_record)?;
            let mut approvals = transaction
                .open_table(OPERATION_APPROVAL_DIGESTS)
                .map_err(|error| StoreError::Table(error.to_string()))?;
            if approvals.get(digest).map_err(|error| StoreError::Db(error.to_string()))?.is_some() {
                return Err(StoreError::Conflict("mutation approval digest has already been consumed".to_string()));
            }
            approvals
                .insert(digest, approval_bytes.as_slice())
                .map_err(|error| StoreError::Db(error.to_string()))?;
        }
        insert_started_operation_run(&transaction, plan, storage_key, bytes.as_slice())?;
        transaction.commit().map_err(|error| StoreError::Db(error.to_string()))?;
        Ok(record)
    }

    pub fn verify_or_claim_mutation_approval(
        &self,
        approval_digest: &str,
        invocation_identity: &str,
        run_id: crate::engine::executor::RunId,
    ) -> Result<(), StoreError> {
        if !crate::operation::identity::validate(approval_digest)
            || !crate::operation::identity::validate(invocation_identity)
        {
            return Err(StoreError::Conflict("mutation approval binding identity is invalid".to_string()));
        }
        let transaction = self.db.begin_write().map_err(|error| StoreError::Db(error.to_string()))?;
        {
            let mut approvals = transaction
                .open_table(OPERATION_APPROVAL_DIGESTS)
                .map_err(|error| StoreError::Table(error.to_string()))?;
            if let Some(existing) = approvals.get(approval_digest).map_err(|error| StoreError::Db(error.to_string()))? {
                let record: ConsumedApprovalRecord = deserialize(existing.value())?;
                if record.invocation_identity == invocation_identity && record.run_id == run_id {
                    return Ok(());
                }
                return Err(StoreError::Conflict(
                    "mutation approval digest has already been consumed by another invocation or run".to_string(),
                ));
            }
            let record = ConsumedApprovalRecord {
                approval_digest: approval_digest.to_string(),
                invocation_identity: invocation_identity.to_string(),
                run_id,
                observed_epoch_millis: 0,
            };
            let bytes = serialize(&record)?;
            approvals
                .insert(approval_digest, bytes.as_slice())
                .map_err(|error| StoreError::Db(error.to_string()))?;
        }
        transaction.commit().map_err(|error| StoreError::Db(error.to_string()))?;
        Ok(())
    }

    pub fn finish_operation_run(&self, record: &crate::operation::RunRecord) -> Result<(), StoreError> {
        self.finish_operation_run_for_key(&record.invocation_identity, record)
    }

    pub fn finish_operation_run_for_key(
        &self,
        storage_key: &str,
        record: &crate::operation::RunRecord,
    ) -> Result<(), StoreError> {
        if record.state == crate::operation::RunState::Started || record.finished_epoch_millis.is_none() {
            return Err(StoreError::Conflict("operation terminal record is not finished".to_string()));
        }
        if record.finished_epoch_millis.is_some_and(|finished| finished < record.started_epoch_millis) {
            return Err(StoreError::Conflict("operation terminal observation predates its durable start".to_string()));
        }
        let transaction = self.db.begin_write().map_err(|error| StoreError::Db(error.to_string()))?;
        let bytes = serialize(record)?;
        {
            let mut table =
                transaction.open_table(OPERATION_RUNS).map_err(|error| StoreError::Table(error.to_string()))?;
            let mut unsettled = transaction
                .open_table(OPERATION_UNSETTLED_RUNS)
                .map_err(|error| StoreError::Table(error.to_string()))?;
            let current: crate::operation::RunRecord = {
                let current = table
                    .get(storage_key)
                    .map_err(|error| StoreError::Db(error.to_string()))?
                    .ok_or_else(|| StoreError::Conflict("operation durable start is missing".to_string()))?;
                deserialize(current.value())?
            };
            if !terminal_matches_start(&current, record) {
                return Err(StoreError::Conflict(
                    "operation durable start does not match the terminal backend attempt".to_string(),
                ));
            }
            table
                .insert(storage_key, bytes.as_slice())
                .map_err(|error| StoreError::Db(error.to_string()))?;
            if record.state == crate::operation::RunState::Unknown {
                unsettled
                    .insert(record.invocation_identity.as_str(), bytes.as_slice())
                    .map_err(|error| StoreError::Db(error.to_string()))?;
            } else {
                let should_clear = match unsettled
                    .get(record.invocation_identity.as_str())
                    .map_err(|error| StoreError::Db(error.to_string()))?
                {
                    Some(existing) => {
                        let unsettled_record: crate::operation::RunRecord = deserialize(existing.value())?;
                        unsettled_record.run_id == record.run_id
                    }
                    None => false,
                };
                if should_clear {
                    unsettled
                        .remove(record.invocation_identity.as_str())
                        .map_err(|error| StoreError::Db(error.to_string()))?;
                }
            }
        }
        insert_standard_operation_run(&transaction, record)?;
        transaction.commit().map_err(|error| StoreError::Db(error.to_string()))?;
        Ok(())
    }

    pub fn load_operation_run(
        &self,
        invocation_identity: &str,
    ) -> Result<Option<crate::operation::RunRecord>, StoreError> {
        let transaction = self.db.begin_read().map_err(|error| StoreError::Db(error.to_string()))?;
        let table = transaction.open_table(OPERATION_RUNS).map_err(|error| StoreError::Table(error.to_string()))?;
        deserialize_optional(table.get(invocation_identity).map_err(|error| StoreError::Db(error.to_string()))?)
    }

    pub fn load_unsettled_operation_run(
        &self,
        invocation_identity: &str,
    ) -> Result<Option<crate::operation::RunRecord>, StoreError> {
        let transaction = self.db.begin_read().map_err(|error| StoreError::Db(error.to_string()))?;
        let unsettled =
            transaction.open_table(OPERATION_UNSETTLED_RUNS).map_err(|error| StoreError::Table(error.to_string()))?;
        if let Some(record) = deserialize_optional::<crate::operation::RunRecord>(
            unsettled.get(invocation_identity).map_err(|error| StoreError::Db(error.to_string()))?,
        )? {
            return Ok(Some(record));
        }
        let table = transaction.open_table(OPERATION_RUNS).map_err(|error| StoreError::Table(error.to_string()))?;
        let fallback = deserialize_optional::<crate::operation::RunRecord>(
            table.get(invocation_identity).map_err(|error| StoreError::Db(error.to_string()))?,
        )?;
        Ok(fallback.filter(|record| {
            matches!(record.state, crate::operation::RunState::Started | crate::operation::RunState::Unknown)
        }))
    }
}

#[allow(
    unknown_lints,
    assertion_density,
    reason = "the transaction writes one exact compatibility record and one exact detail record with fail-closed errors"
)]
fn insert_standard_operation_run(
    transaction: &redb::WriteTransaction,
    record: &crate::operation::RunRecord,
) -> Result<(), StoreError> {
    let failure_count = usize::from(record.state != crate::operation::RunState::Completed);
    let run = RunRecord {
        run_id: record.run_id,
        owner: RunOwner::Unscoped,
        workflow_name: format!("operation:{}", record.invocation_identity),
        started_epoch_ms: record.started_epoch_millis,
        finished_epoch_ms: record.finished_epoch_millis,
        node_count: 1,
        cache_hits: 0,
        failures: failure_count,
    };
    let run_bytes = serialize(&run)?;
    {
        let mut runs = transaction.open_table(RUNS).map_err(|error| StoreError::Table(error.to_string()))?;
        if runs.get(record.run_id.0).map_err(|error| StoreError::Db(error.to_string()))?.is_some() {
            return Err(StoreError::Conflict("operation run identity is already persisted".to_string()));
        }
        runs.insert(record.run_id.0, run_bytes.as_slice())
            .map_err(|error| StoreError::Db(error.to_string()))?;
    }
    let details = operation_run_details(record);
    let detail_bytes = serialize(&details)?;
    let mut table = transaction.open_table(RUN_DETAILS).map_err(|error| StoreError::Table(error.to_string()))?;
    table
        .insert(record.run_id.0, detail_bytes.as_slice())
        .map_err(|error| StoreError::Db(error.to_string()))?;
    Ok(())
}

#[allow(
    unknown_lints,
    assertion_density,
    reason = "one metadata-only projection keeps terminal status and exact backend route visible"
)]
fn operation_run_details(record: &crate::operation::RunRecord) -> RunDetailRecord {
    let status = if record.state == crate::operation::RunState::Completed {
        RunNodeDetailStatus::Completed
    } else {
        RunNodeDetailStatus::Failed
    };
    let node_id = crate::engine::workflow::NodeId(OPERATION_RUN_NODE_ID);
    RunDetailRecord {
        run_id: record.run_id,
        nodes: vec![RunNodeDetail {
            node_id,
            node_label: format!(
                "operation:{}:{}:{}",
                record.backend_attempt.route.backend_class.label(),
                record.backend_attempt.route.backend_identity,
                record.backend_attempt.state.label()
            ),
            status,
            cached: false,
            outputs: Vec::new(),
            error: (record.state != crate::operation::RunState::Completed).then(|| record.diagnostic.clone()),
            policy_decision: None,
            input_hash: None,
        }],
        observed_completion_order: vec![node_id],
    }
}

fn terminal_matches_start(current: &crate::operation::RunRecord, terminal: &crate::operation::RunRecord) -> bool {
    current.state == crate::operation::RunState::Started
        && current.run_id == terminal.run_id
        && current.backend_attempt.attempt_identity == terminal.backend_attempt.attempt_identity
        && current.backend_attempt.route == terminal.backend_attempt.route
        && current.backend_attempt.state == crate::operation::BackendAttemptState::Admitted
}
