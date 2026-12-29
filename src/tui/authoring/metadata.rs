//! Typed descriptor metadata shared by editor rows and the portable capability matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    Workflow,
    Node,
    Graph,
    Credential,
    Runner,
    Trigger,
    Operation,
    Identity,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueKind {
    Text,
    Boolean,
    UnsignedInteger,
    SignedInteger,
    Timestamp,
    Choice,
    Predicate,
    Path,
    TypedRow,
    AdmittedPlan,
    AllocatedIdentity,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    Required,
    Optional,
    Repeated,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spec {
    pub owner: Owner,
    pub value_kind: ValueKind,
    pub shape: Shape,
    pub parser: &'static str,
    pub validator: &'static str,
    pub mutation_target: &'static str,
}

struct OwnerRule {
    prefixes: &'static [&'static str],
    owner: Owner,
    parser: &'static str,
    validator: &'static str,
    mutation_target: &'static str,
}

const OWNER_RULES: &[OwnerRule] = &[
    OwnerRule {
        prefixes: &["config.operation.", "config.operation_pack.", "operation."],
        owner: Owner::Operation,
        parser: "operation::Builder::apply",
        validator: "operation::planning::validate_plan_admission",
        mutation_target: "Workflow.configs / admitted InvocationPlan",
    },
    OwnerRule {
        prefixes: &["config."],
        owner: Owner::Node,
        parser: "node::apply",
        validator: "NodeKindProvider::validate_config + aggregate admission",
        mutation_target: "Workflow.configs + reconciled graph ports",
    },
    OwnerRule {
        prefixes: &["source."],
        owner: Owner::Workflow,
        parser: "editing::source::apply_source_edit",
        validator: "authoring::shell::preview + Store::admit_source_draft CAS",
        mutation_target: "durable SourceDraft; explicit admission replaces Workflow",
    },
    OwnerRule {
        prefixes: &["workflow."],
        owner: Owner::Workflow,
        parser: "workflow::apply",
        validator: "workflow::validate + metadata parser",
        mutation_target: "Workflow.meta + trigger workflow references",
    },
    OwnerRule {
        prefixes: &["graph."],
        owner: Owner::Graph,
        parser: "workflow::apply",
        validator: "workflow::validate + checked graph admission",
        mutation_target: "Workflow.graph",
    },
    OwnerRule {
        prefixes: &["credential."],
        owner: Owner::Credential,
        parser: "workflow::apply",
        validator: "credentials::validate_secret_ref",
        mutation_target: "Workflow.credentials / opaque references only",
    },
    OwnerRule {
        prefixes: &["runner."],
        owner: Owner::Runner,
        parser: "workflow::apply",
        validator: "engine::runner::runtime_bindings + workflow::validate",
        mutation_target: "Workflow.runner",
    },
    OwnerRule {
        prefixes: &["trigger."],
        owner: Owner::Trigger,
        parser: "workflow::apply",
        validator: "trigger parsers + workflow::validate",
        mutation_target: "Workflow.triggers / no scheduler or listener",
    },
];

const DEFAULT_OWNER_RULE: OwnerRule = OwnerRule {
    prefixes: &[],
    owner: Owner::Identity,
    parser: "checked workflow allocation",
    validator: "Workflow::validate_aggregate_ownership",
    mutation_target: "Workflow.graph + config owner identity",
};

const REPEATED_CONTAINS: &[&str] = &[
    "[]",
    "{}",
    ".env.",
    ".headers.",
    ".branches.",
    ".input_mappings.",
    ".output_mappings.",
];

const REPEATED_PREFIXES: &[&str] = &["graph.port.", "graph.edge.", "credential.env.", "trigger."];

fn value_kind_for(owner: Owner, id: &str, leaf: &str, repeated: bool) -> ValueKind {
    match owner {
        Owner::Operation => return ValueKind::AdmittedPlan,
        Owner::Identity => return ValueKind::AllocatedIdentity,
        Owner::Workflow | Owner::Node | Owner::Graph | Owner::Credential | Owner::Runner | Owner::Trigger => {}
    }
    if id == "graph.port.id" {
        return ValueKind::UnsignedInteger;
    }
    match leaf {
        "pipe_stdin"
        | "overwrite"
        | "enabled"
        | "required"
        | "identity_bound"
        | "prohibit_self_approval"
        | "approval_must_be_fresh_at_resume" => ValueKind::Boolean,
        "x" | "y" | "schedule_next_run_epoch_ms" => ValueKind::SignedInteger,
        "timeout_secs"
        | "max_bytes"
        | "retry_limit"
        | "decision_ttl_millis"
        | "resume_ttl_millis"
        | "schedule_interval_secs"
        | "move" => ValueKind::UnsignedInteger,
        "created" | "modified" => ValueKind::Timestamp,
        "predicate" => ValueKind::Predicate,
        "path" | "cwd" | "prompt_file" | "catalog_path" | "instances_path" | "executable_path" => ValueKind::Path,
        "method"
        | "operation"
        | "target"
        | "output_mode"
        | "policy"
        | "direction"
        | "provider"
        | "effect_policy"
        | "cache_policy"
        | "retry_policy"
        | "artifact_policy"
        | "kind"
        | "source_kind"
        | "overlap_policy"
        | "idempotency_policy"
        | "auth_kind"
        | "clock_source"
        | "on_rejection"
        | "on_expiry"
        | "schedule_missed_run_policy" => ValueKind::Choice,
        _ if repeated => ValueKind::TypedRow,
        _ => ValueKind::Text,
    }
}

pub fn spec(id: &str) -> Spec {
    let rule = OWNER_RULES
        .iter()
        .find(|rule| rule.prefixes.iter().any(|prefix| id.starts_with(prefix)))
        .unwrap_or(&DEFAULT_OWNER_RULE);
    let leaf = id.rsplit('.').next().unwrap_or(id);
    let repeated = REPEATED_CONTAINS.iter().any(|needle| id.contains(needle))
        || REPEATED_PREFIXES.iter().any(|prefix| id.starts_with(prefix));
    let shape = if repeated {
        Shape::Repeated
    } else if id.starts_with("runner.")
        || matches!(
            leaf,
            "cwd"
                | "body"
                | "content"
                | "prompt_file"
                | "model_hint"
                | "session"
                | "delegated_policy_reference"
                | "tool_policy"
        )
    {
        Shape::Optional
    } else {
        Shape::Required
    };
    Spec {
        owner: rule.owner,
        value_kind: value_kind_for(rule.owner, id, leaf, repeated),
        shape,
        parser: rule.parser,
        validator: rule.validator,
        mutation_target: rule.mutation_target,
    }
}
