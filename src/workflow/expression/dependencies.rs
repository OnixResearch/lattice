//! Pure adapters from Lattice workflow values to expression dependency facts.

#[path = "inventory/portable.rs"]
mod portable_inventory;
#[path = "inventory/runtime.rs"]
mod runtime_inventory;

pub use lattice_core::expression_dependencies::ExecutionDependency;
pub use lattice_core::expression_dependencies::ExpressionDependency;
pub use lattice_core::expression_dependencies::ExpressionDependencyIssue;
pub use lattice_core::expression_dependencies::ExpressionDependencyIssueCode;
pub use lattice_core::expression_dependencies::ExpressionDependencyProjection;

// r[impl lattice.workflow_validation.explicit_dependencies.projection]
pub fn workflow_projection(
    workflow: &crate::engine::workflow::Workflow,
) -> Result<ExpressionDependencyProjection, Vec<ExpressionDependencyIssue>> {
    let fields = runtime_inventory::fields(workflow)?;
    let node_ids = workflow.graph.nodes().map(|node| node.id.0).collect::<std::collections::BTreeSet<_>>();
    let output_ports = workflow
        .graph
        .nodes()
        .flat_map(|node| {
            node.output_ports.iter().map(move |port| lattice_core::expression_dependencies::OutputPortFact {
                producer_node: node.id.0,
                output_port: lattice_core::expressions::ExpressionPortId(port.id.0),
            })
        })
        .collect::<Vec<_>>();
    let data_dependencies = workflow
        .graph
        .edges()
        .iter()
        .filter_map(|edge| {
            let producer_node = workflow.graph.port_owner(edge.source)?;
            let consumer_node = workflow.graph.port_owner(edge.target)?;
            Some(ExecutionDependency {
                producer_node: producer_node.0,
                consumer_node: consumer_node.0,
            })
        })
        .collect::<Vec<_>>();
    let available = workflow
        .graph
        .nodes()
        .map(|node| node.input_ports.len().saturating_add(node.output_ports.len()))
        .sum::<usize>();
    debug_assert!(output_ports.len() <= available);
    debug_assert!(data_dependencies.len() <= workflow.graph.edges().len());
    let base = lattice_core::expression_dependencies::project_expression_dependencies(
        &fields,
        &node_ids,
        &output_ports,
        &data_dependencies,
    );
    let named_output_ports = workflow
        .graph
        .nodes()
        .flat_map(|node| {
            node.output_ports
                .iter()
                .map(move |port| ((node.id.0, port.label.as_str()), port.id.0))
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    let pack_configs = workflow
        .graph
        .nodes()
        .filter_map(|node| match workflow.node_config(node.id) {
            Some(crate::engine::workflow::NodeConfig::OperationPack(pack_config)) => Some((node.id.0, pack_config)),
            _ => None,
        })
        .collect::<Vec<_>>();
    merge_operation_pack_dependencies(base, &pack_configs, &node_ids, &named_output_ports)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextError {
    pub consumer_node: u64,
    pub config_field_path: String,
    pub producer_node: u64,
    pub producer_output_port: lattice_core::expressions::ExpressionPortId,
}

pub fn context_for_consumer(
    dependencies: &[ExpressionDependency],
    consumer_node: u64,
    port_values: &std::collections::HashMap<crate::engine::workflow::PortId, crate::engine::value::Value>,
) -> Result<crate::expressions::ExpressionContext, ContextError> {
    let selected = dependencies.iter().filter(|dependency| dependency.consumer_node == consumer_node);
    let values = selected
        .map(|dependency| {
            let value = port_values
                .get(&crate::engine::workflow::PortId(dependency.producer_output_port.0))
                .ok_or_else(|| ContextError {
                    consumer_node,
                    config_field_path: dependency.config_field_path.clone(),
                    producer_node: dependency.producer_node,
                    producer_output_port: dependency.producer_output_port,
                })?;
            Ok(((dependency.producer_node, dependency.producer_output_port), value.clone()))
        })
        .collect::<Result<std::collections::HashMap<_, _>, ContextError>>()?;
    Ok(crate::expressions::ExpressionContext::new(values))
}

pub fn portable_projection(
    portable: &crate::workflow_format::PortableWorkflow,
) -> Result<ExpressionDependencyProjection, Vec<ExpressionDependencyIssue>> {
    let fields = portable_inventory::fields(&portable.configs);
    let node_ids = portable.nodes.iter().map(|node| node.id).collect::<std::collections::BTreeSet<_>>();
    let output_ports = portable
        .nodes
        .iter()
        .flat_map(|node| {
            node.output_ports.iter().map(move |port| lattice_core::expression_dependencies::OutputPortFact {
                producer_node: node.id,
                output_port: lattice_core::expressions::ExpressionPortId(port.id),
            })
        })
        .collect::<Vec<_>>();
    let port_owners = portable
        .nodes
        .iter()
        .flat_map(|node| node.input_ports.iter().chain(&node.output_ports).map(move |port| (port.id, node.id)))
        .collect::<std::collections::BTreeMap<_, _>>();
    let data_dependencies = portable
        .edges
        .iter()
        .filter_map(|edge| {
            Some(ExecutionDependency {
                producer_node: *port_owners.get(&edge.source)?,
                consumer_node: *port_owners.get(&edge.target)?,
            })
        })
        .collect::<Vec<_>>();
    debug_assert!(output_ports.len() <= port_owners.len());
    debug_assert!(data_dependencies.len() <= portable.edges.len());
    let base = lattice_core::expression_dependencies::project_expression_dependencies(
        &fields,
        &node_ids,
        &output_ports,
        &data_dependencies,
    );
    let named_output_ports = portable
        .nodes
        .iter()
        .flat_map(|node| {
            node.output_ports
                .iter()
                .map(move |port| ((node.id, port.label.as_str()), port.id))
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    let pack_configs = portable
        .configs
        .iter()
        .filter_map(|config| {
            (config.kind == "operation_pack")
                .then(|| config.operation_pack.as_ref().map(|pack_config| (config.node_id, pack_config)))
                .flatten()
        })
        .collect::<Vec<_>>();
    merge_operation_pack_dependencies(base, &pack_configs, &node_ids, &named_output_ports)
}

struct PackDependencyAccumulator {
    extra_expr: std::collections::BTreeSet<ExpressionDependency>,
    extra_exec: std::collections::BTreeSet<ExecutionDependency>,
    issues: Vec<ExpressionDependencyIssue>,
}

fn pack_dependency_issue(
    code: ExpressionDependencyIssueCode,
    consumer_node: u64,
    config_field_path: String,
    producer_node: Option<u64>,
    message: String,
) -> ExpressionDependencyIssue {
    ExpressionDependencyIssue {
        code,
        consumer_node,
        config_field_path,
        producer_node,
        producer_output_port: None,
        message,
    }
}

fn collect_pack_node_dependencies(
    consumer_node: u64,
    pack_config: &crate::operation_pack::OperationPackNodeConfig,
    node_ids: &std::collections::BTreeSet<u64>,
    named_output_ports: &std::collections::BTreeMap<(u64, &str), u64>,
    acc: &mut PackDependencyAccumulator,
) {
    match crate::operation_pack::node::collect_binding_refs(pack_config) {
        Ok(bindings) => {
            for (field_path, binding) in bindings {
                if binding.source_node_id == consumer_node {
                    acc.issues.push(pack_dependency_issue(
                        ExpressionDependencyIssueCode::SelfReference,
                        consumer_node,
                        field_path,
                        Some(binding.source_node_id),
                        "operation pack binding cannot reference its own node".to_string(),
                    ));
                } else if !node_ids.contains(&binding.source_node_id) {
                    acc.issues.push(pack_dependency_issue(
                        ExpressionDependencyIssueCode::MissingProducerNode,
                        consumer_node,
                        field_path,
                        Some(binding.source_node_id),
                        format!("operation pack binding references missing upstream node {}", binding.source_node_id),
                    ));
                } else if let Some(&port_id) =
                    named_output_ports.get(&(binding.source_node_id, binding.source_port.as_str()))
                {
                    acc.extra_expr.insert(ExpressionDependency {
                        consumer_node,
                        config_field_path: field_path,
                        producer_node: binding.source_node_id,
                        producer_output_port: lattice_core::expressions::ExpressionPortId(port_id),
                    });
                    acc.extra_exec.insert(ExecutionDependency {
                        producer_node: binding.source_node_id,
                        consumer_node,
                    });
                } else {
                    acc.issues.push(pack_dependency_issue(
                        ExpressionDependencyIssueCode::MissingProducerOutputPort,
                        consumer_node,
                        field_path,
                        Some(binding.source_node_id),
                        format!("upstream node {} has no output port '{}'", binding.source_node_id, binding.source_port),
                    ));
                }
            }
        }
        Err(errors) => {
            for (field_path, message) in errors {
                acc.issues.push(pack_dependency_issue(
                    ExpressionDependencyIssueCode::InvalidSyntax,
                    consumer_node,
                    field_path,
                    None,
                    message,
                ));
            }
        }
    }
}

fn merge_operation_pack_dependencies(
    base: Result<ExpressionDependencyProjection, Vec<ExpressionDependencyIssue>>,
    pack_configs: &[(u64, &crate::operation_pack::OperationPackNodeConfig)],
    node_ids: &std::collections::BTreeSet<u64>,
    named_output_ports: &std::collections::BTreeMap<(u64, &str), u64>,
) -> Result<ExpressionDependencyProjection, Vec<ExpressionDependencyIssue>> {
    let (mut projection, initial_issues) = match base {
        Ok(projection) => (Some(projection), Vec::new()),
        Err(issues) => (None, issues),
    };
    let mut acc = PackDependencyAccumulator {
        extra_expr: std::collections::BTreeSet::new(),
        extra_exec: std::collections::BTreeSet::new(),
        issues: initial_issues,
    };
    for &(consumer_node, pack_config) in pack_configs {
        collect_pack_node_dependencies(consumer_node, pack_config, node_ids, named_output_ports, &mut acc);
    }
    if !acc.issues.is_empty() {
        return Err(acc.issues);
    }
    let mut projection = projection.take().unwrap_or(ExpressionDependencyProjection {
        expression_dependencies: Vec::new(),
        execution_dependencies: Vec::new(),
    });
    let mut expr_set: std::collections::BTreeSet<_> = projection.expression_dependencies.into_iter().collect();
    expr_set.extend(acc.extra_expr);
    projection.expression_dependencies = expr_set.into_iter().collect();

    let mut exec_set: std::collections::BTreeSet<_> = projection.execution_dependencies.into_iter().collect();
    exec_set.extend(acc.extra_exec);
    projection.execution_dependencies = exec_set.into_iter().collect();
    Ok(projection)
}
